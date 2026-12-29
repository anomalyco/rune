//! The CAMetalLayer a surface presents into, and its drawables. When the view's root layer is not
//! already a `CAMetalLayer`, `raw_layer` attaches a KVO-synchronized sublayer that follows the
//! view's bounds and the screen's scale as they change.

#![allow(unsafe_code)]

mod edr;
mod hosting;
#[cfg(test)]
mod hosting_tests;
pub(super) mod raw_layer;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};

use rune_objc::core_graphics::CGColorSpace;
use rune_objc::quartz_core::{CAMetalDrawable, CAMetalLayer, CATransaction};
use rune_objc::{CGSize, CfRef, Retained, autoreleasepool};
use rune_core::sync::Mutex;

use crate::present_gate::PresentGate;

use crate::surface_hdr::{
    ColorSpaceAction, SURFACE_FORMATS, format_color_spaces, resolve_compact_wide_color,
    validate_color_space,
};

use super::format::{compact_pixel_format, try_pixel_format, try_view_pixel_format};
use super::resource::{MetalTexture, TextureRaw, copy_view_formats};
use super::submit::{IN_FLIGHT, PaceWake};
use super::{MetalDevice, Obj, Shared, send_sync};

pub(super) use self::edr::{edr_metadata_available, set_edr_metadata};
#[cfg(target_os = "macos")]
use hosting::CachedWindow;

/// Monotonic surface identifier for per-surface in-flight pacing and completion wakes.
static NEXT_SURFACE_ID: AtomicU64 = AtomicU64::new(1);

const TIMEOUT_NONE: u8 = 0;
const TIMEOUT_SLOT_BUSY: u8 = 1;
const TIMEOUT_NEXT_DRAWABLE_NIL: u8 = 2;

struct ConfiguredSurface {
    shared: Arc<Shared>,
    config: crate::types::SurfaceConfiguration,
    compact: Option<crate::CompactWideColorFormat>,
    view_formats: Option<Arc<[crate::types::TextureFormat]>>,
    /// Maximum in-flight GPU frames for this surface (`1` for 2-drawable double buffering, `2`
    /// for 3-drawable triple buffering), matching `CAMetalLayer.maximumDrawableCount - 1`.
    max_in_flight: usize,
    /// When `configure` explicitly tags the layer (`Srgb`, `DisplayP3`, `Extended*`, `Bt2100*`),
    /// keeps the layer's pre-override `colorspace` (`Some(cs)` or `None` for unmanaged) so a later
    /// `SurfaceColorSpace::Auto` reconfigure restores it instead of leaving an HDR tag behind.
    overridden_auto_colorspace: Option<Option<CfRef<CGColorSpace>>>,
}

impl ConfiguredSurface {
    fn matches_non_size(&self, shared: &Arc<Shared>, config: &crate::types::SurfaceConfiguration, compact: Option<crate::CompactWideColorFormat>, max_in_flight: usize) -> bool {
        let crate::types::SurfaceConfiguration { usage, format, color_space, width: _, height: _, present_mode, desired_maximum_frame_latency, alpha_mode, view_formats } = config;
        Arc::ptr_eq(&self.shared, shared) && self.compact == compact && self.max_in_flight == max_in_flight
            && self.config.usage == *usage && self.config.format == *format && self.config.color_space == *color_space
            && self.config.present_mode == *present_mode && self.config.alpha_mode == *alpha_mode
            && self.config.desired_maximum_frame_latency == *desired_maximum_frame_latency
            && self.config.view_formats == *view_formats
    }
}

impl std::fmt::Debug for ConfiguredSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfiguredSurface")
            .field("format", &self.config.format)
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
    /// Set by `release_hidden_drawables` until restored (with drawable count applied) or reconfigured.
    drawables_released: AtomicBool,
    /// Three-state host occlusion override (`hosting::HOST_OCCLUSION_*`) honored with or without
    /// `off_main_lease`; defaults to `AUTO` (AppKit `occlusionState` on main, visible when leased).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(super) host_occluded: AtomicU8,
    /// `true` while an exclusive off-main-thread `MetalSurfaceLease` owns drawable acquisition.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(super) off_main_lease: AtomicBool,
    /// Serialized `(suppressed, generation)` gate shared with each checked-out `MetalOutput`
    /// so stale or hidden drawables are never presented.
    present_gate: Arc<PresentGate>,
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
        self.drawables_released.store(false, Ordering::Relaxed);
        self.host_occluded.store(hosting::HOST_OCCLUSION_AUTO, Ordering::Relaxed);
        self.off_main_lease.store(false, Ordering::Relaxed);
        self.present_gate.allow();
        if let Some(cfg) = self.configured.get_mut().take() {
            cfg.shared.cancel_pace_wake(self.id);
        }
        raw_layer::detach_if_observer(&self.layer);
    }
}

#[derive(Debug)]
pub(crate) struct MetalOutput {
    pub(super) drawable: Option<Obj<CAMetalDrawable>>,
    /// The layer's `presentsWithTransaction` when the drawable was acquired.
    pub(super) transaction: bool,
    pub(super) surface_id: u64,
    shared: Option<Arc<Shared>>,
    /// Surface's checked-out drawable counter, decremented on drop after `drawable` is released
    /// (and, on present, after `MetalQueue::present` has pushed the submission to `Shared::frames`).
    acquired_drawables: Option<Arc<AtomicUsize>>,
    /// Shared `(gate, acquired_generation)` checked under lock right before `presentDrawable:`.
    pub(super) present_gate: Option<(Arc<PresentGate>, u64)>,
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
    Preserve(Option<CfRef<CGColorSpace>>),
    Tagged(CfRef<CGColorSpace>),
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
        drawables_released: AtomicBool::new(false),
        host_occluded: AtomicU8::new(hosting::HOST_OCCLUSION_AUTO),
        off_main_lease: AtomicBool::new(false),
        present_gate: Arc::new(PresentGate::new()),
    }
}

pub(super) fn capabilities_direct() -> crate::types::SurfaceCapabilities {
    let support = edr::color_space_support();
    let formats = SURFACE_FORMATS.to_vec();
    crate::types::SurfaceCapabilities {
        format_capabilities: formats
            .iter()
            .map(|&format| crate::types::SurfaceFormatCapabilities {
                format,
                color_spaces: format_color_spaces(format, support),
            })
            .collect(),
        formats,
        present_modes: vec![crate::types::PresentMode::Fifo, crate::types::PresentMode::Immediate],
        alpha_modes: vec![crate::types::CompositeAlphaMode::Opaque, crate::types::CompositeAlphaMode::PostMultiplied],
        usages: crate::types::TextureUsages::RENDER_ATTACHMENT
            | crate::types::TextureUsages::COPY_SRC
            | crate::types::TextureUsages::COPY_DST
            | crate::types::TextureUsages::TEXTURE_BINDING,
    }
}

pub(super) fn display_hdr_info_direct(layer: &CAMetalLayer) -> crate::types::DisplayHdrInfo {
    hosting::display_hdr_info_for_layer(layer).unwrap_or_default()
}


impl MetalSurface {
    pub(super) fn layer(&self) -> &CAMetalLayer { &self.layer }

    pub(super) fn set_compact_wide_color(&self, compact: bool) {
        self.compact_wide_color.store(compact, Ordering::Release);
    }

    pub(super) fn set_host_occluded(&self, occluded: bool) {
        let state = if occluded { hosting::HOST_OCCLUSION_OCCLUDED } else { hosting::HOST_OCCLUSION_VISIBLE };
        self.host_occluded.store(state, Ordering::Release);
    }

    pub(super) fn set_off_main_lease(&self, active: bool) {
        self.off_main_lease.store(active, Ordering::Release);
    }

    pub(super) fn active_compact_wide_color(&self) -> Option<crate::CompactWideColorFormat> {
        self.configured.lock().as_ref().and_then(|c| c.compact)
    }

    /// Releases `CAMetalLayer` drawables while the hosting window is hidden or minimised.
    ///
    /// Suppresses new acquires and unsubmitted `presentDrawable:` calls, shrinks `drawableSize` to
    /// `1×1` inside an action-disabled `CATransaction` (without touching `CALayer.contents`, which
    /// `CAMetalLayer` owns for its private `CAImageQueue`, and without flushing synchronously
    /// while holding `layer_lock`), reaps completed submissions, and lowers `maximumDrawableCount`
    /// to `2` once idle. Returns `true` when a drawable is still checked out or in flight on the
    /// GPU so the caller can re-run after retirement drains.
    #[cfg_attr(feature = "test-gpu-noop", allow(dead_code))]
    pub(super) fn release_hidden_drawables(&self) -> bool {
        let _layer_guard = self.layer_lock.lock();
        let _ = self.present_gate.suppress_and_bump();
        self.drawables_released.store(true, Ordering::Release);
        let shared = self.configured.lock().as_ref().map(|c| c.shared.clone());
        if let Some(shared) = &shared {
            shared.reap();
            shared.cancel_pace_wake(self.id);
        }
        self.wake_armed.store(false, Ordering::Release);
        let still_busy = self.acquired_drawables.load(Ordering::Acquire) != 0
            || shared.as_ref().is_some_and(|s| s.oldest_in_flight_surface(self.id).is_some());
        in_disabled_transaction(|| {
            self.layer.set_drawable_size(CGSize::new(1.0, 1.0));
            if !still_busy && shared.is_some() {
                // Minimum valid `CAMetalLayer.maximumDrawableCount` on Apple platforms is 2;
                // safe here because `acquired_drawables == 0` and no GPU frame is in flight.
                self.layer.set_maximum_drawable_count(2);
            }
        });
        still_busy
    }

    /// Restores `CAMetalLayer.maximumDrawableCount` and `drawableSize` to the configured dimensions
    /// and re-enables drawable acquisition and presentation.
    #[cfg_attr(feature = "test-gpu-noop", allow(dead_code))]
    pub(super) fn restore_hidden_drawables(&self, width: u32, height: u32) {
        let _layer_guard = self.layer_lock.lock();
        let (shared, target_count) = match self.configured.lock().as_ref() {
            Some(cfg) => (Some(cfg.shared.clone()), Some((cfg.max_in_flight + 1).clamp(2, 3))),
            None => (None, None),
        };
        let can_lower = target_count == Some(2)
            && self.acquired_drawables.load(Ordering::Acquire) == 0
            && shared.as_ref().is_none_or(|s| {
                s.reap();
                s.oldest_in_flight_surface(self.id).is_none()
            });
        let (restored_w, restored_h) = (width.max(1), height.max(1));
        let count_applied = target_count.is_none_or(|count| count > 2 || can_lower);
        in_disabled_transaction(|| {
            if let Some(count) = target_count
                && (count > 2 || can_lower)
            {
                self.layer.set_maximum_drawable_count(count);
            }
            self.layer.set_drawable_size(CGSize::new(f64::from(restored_w), f64::from(restored_h)));
        });
        if let Some(cfg) = self.configured.lock().as_mut() {
            (cfg.config.width, cfg.config.height) = (restored_w, restored_h);
        }
        self.drawables_released.store(!count_applied, Ordering::Release);
        self.present_gate.allow();
    }

    /// Updates `max_in_flight` (`1` for 2 drawables, `2` for 3 drawables) and
    /// `CAMetalLayer.maximumDrawableCount` atomically under `layer_lock` without running a full
    /// `Surface::configure`.
    ///
    /// Leaves `drawableSize` and the layer's drawable pool untouched on visible demotion: cycling
    /// `drawableSize` through `1×1` with an unpresented `nextDrawable()` detaches the still-shown
    /// front buffer from the rebuilt 2-drawable pool and can cause Core Animation to drop the
    /// second of two closely spaced post-idle presents (#13480).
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
        if self.present_gate.is_suppressed() {
            let mut guard = self.configured.lock();
            let Some(cfg) = guard.as_mut() else { return false };
            (cfg.max_in_flight, cfg.config.desired_maximum_frame_latency) = (clamped, clamped as u32);
            return true;
        }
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
            (cfg.max_in_flight, cfg.config.desired_maximum_frame_latency) = (clamped, clamped as u32);
        }
        self.layer.set_maximum_drawable_count(clamped + 1);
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

fn in_disabled_transaction(f: impl FnOnce()) {
    autoreleasepool(|| {
        struct CommitGuard;
        impl Drop for CommitGuard { fn drop(&mut self) { CATransaction::commit(); } }
        CATransaction::begin();
        let _commit = CommitGuard;
        CATransaction::set_disable_actions(true);
        f();
    });
}

impl MetalSurface {
    fn try_fast_configure(&self, device: &MetalDevice, config: &crate::types::SurfaceConfiguration, max_in_flight: usize) -> bool {
        if config.width == 0 || config.height == 0 { return false; }
        let _layer_guard = self.layer_lock.lock();
        if device.shared.is_lost() || device.shared.error_hub.is_destroyed_or_lost()
            || self.needs_reconfigure.load(Ordering::Acquire) || self.drawables_released.load(Ordering::Acquire)
            || self.present_gate.is_suppressed()
        {
            return false;
        }
        let next_compact = resolve_compact_wide_color(
            self.compact_wide_color.load(Ordering::Acquire), device.shared.supports_bgr10_xr,
            config.format, config.alpha_mode, config.color_space,
        ).map(|(fmt, _)| fmt);
        let mut guard = self.configured.lock();
        let Some(cfg) = guard.as_mut() else { return false; };
        if !cfg.matches_non_size(&device.shared, config, next_compact, max_in_flight) { return false; }
        let resized = cfg.config.width != config.width || cfg.config.height != config.height;
        if resized { (cfg.config.width, cfg.config.height) = (config.width, config.height); }
        drop(guard);
        if resized {
            // `CAMetalLayer.setDrawableSize:` only affects future `nextDrawable()` calls.
            in_disabled_transaction(|| self.layer.set_drawable_size(CGSize::new(f64::from(config.width), f64::from(config.height))));
        }
        true
    }

    pub(super) fn configure_direct(&self, device: &MetalDevice, config: &crate::types::SurfaceConfiguration) {
        let max_in_flight = config.desired_maximum_frame_latency.clamp(1, 2) as usize;
        if self.try_fast_configure(device, config, max_in_flight) { return; }
        if config.format.is_compressed() {
            device.shared.report(
                crate::types::ErrorFilter::Validation,
                format!("compressed texture format {:?} cannot be used as a surface format", config.format),
            );
            return;
        }
        let Some(mut mtl_format) = try_pixel_format(config.format) else {
            device.shared.report(
                crate::types::ErrorFilter::Validation,
                super::unsupported_message(format_args!("surface format {:?}", config.format)),
            );
            return;
        };
        if let Some(&bad_view) = config.view_formats.iter().find(|&&vf| {
            try_view_pixel_format(config.format, Some(vf), crate::types::TextureAspect::All).is_none()
        }) {
            device.shared.report(
                crate::types::ErrorFilter::Validation,
                super::unsupported_message(format_args!("surface view format {bad_view:?} for {:?}", config.format)),
            );
            return;
        }
        let mut action = match validate_color_space(config.format, config.color_space, edr::color_space_support()) {
            Ok(action) => action,
            Err(message) => {
                device.shared.report(crate::types::ErrorFilter::Validation, message);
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
                        crate::types::ErrorFilter::Validation,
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
                    config: config.clone(),
                    compact: compact.map(|(fmt, _)| fmt),
                    view_formats: copy_view_formats(&config.view_formats),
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
            self.drawables_released.store(false, Ordering::Release);
            self.present_gate.allow();

            layer.set_device(Some(&device.shared.device));
            layer.set_pixel_format(mtl_format);
            edr::set_wants_edr(layer, wants_edr);
            if !wants_edr {
                edr::clear_edr_metadata_if_present(layer);
            }
            match target_space {
                ResolvedColorSpace::Preserve(saved) => layer.set_colorspace(saved.as_deref()),
                ResolvedColorSpace::Tagged(space) => layer.set_colorspace(Some(&space)),
            }
            let has_view_alias = config.view_formats.iter().any(|&vf| vf != config.format);
            layer.set_framebuffer_only(
                config.usage == crate::types::TextureUsages::RENDER_ATTACHMENT && !has_view_alias,
            );
            match config.alpha_mode {
                crate::types::CompositeAlphaMode::Auto | crate::types::CompositeAlphaMode::Opaque => layer.set_opaque(true),
                crate::types::CompositeAlphaMode::PreMultiplied | crate::types::CompositeAlphaMode::PostMultiplied => layer.set_opaque(false),
                _ => {}
            }
            layer.set_maximum_drawable_count(max_in_flight + 1);
            layer.set_drawable_size(CGSize::new(f64::from(config.width), f64::from(config.height)));
            // Allow `nextDrawable()` to time out cleanly into `SurfaceStatus::Timeout` instead of
            // blocking the AppKit main thread indefinitely if WindowServer holds all drawables.
            #[cfg(target_os = "macos")]
            {
                layer.set_allows_next_drawable_timeout(true);
                layer.set_display_sync_enabled(!matches!(config.present_mode, crate::types::PresentMode::Immediate | crate::types::PresentMode::AutoNoVsync));
            }
            (prev_shared, prev_configured)
        };
        drop(prev_configured);
        drop(prev_shared);
    }

    pub(super) fn get_current_texture_direct(&self, check_occlusion: bool) -> (Option<MetalTexture>, crate::types::SurfaceStatus, MetalOutput) {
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
                    present_gate: None,
                },
            )
        };
        let layer_guard = self.layer_lock.lock();
        if self.needs_reconfigure.load(Ordering::Acquire) {
            drop(layer_guard);
            return none(crate::types::SurfaceStatus::Outdated, None);
        }
        let (shared, format, usage, view_formats, max_in_flight) = match self.configured.lock().as_ref() {
            Some(cfg) => (Some(cfg.shared.clone()), cfg.config.format, cfg.config.usage, cfg.view_formats.clone(), cfg.max_in_flight),
            None => (None, crate::types::TextureFormat::Bgra8Unorm, crate::types::TextureUsages::RENDER_ATTACHMENT, None, IN_FLIGHT),
        };
        let off_main = self.off_main_lease.load(Ordering::Acquire);
        let Some(present_generation) = self.present_gate.try_acquire_generation() else {
            drop(layer_guard);
            return none(crate::types::SurfaceStatus::Occluded, shared);
        };
        if check_occlusion && self.is_occluded() {
            drop(layer_guard);
            return none(crate::types::SurfaceStatus::Occluded, shared);
        }
        let transaction = self.layer.presents_with_transaction();
        if off_main && transaction {
            // Never commit a synchronous Core Animation transaction from a leased worker thread.
            drop(layer_guard);
            return none(crate::types::SurfaceStatus::Outdated, shared);
        }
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
                    return none(crate::types::SurfaceStatus::Timeout, Some(shared.clone()));
                }
            } else if let Err(target) = shared.try_pace_surface(surface_id, max_in_flight) {
                // Non-transactional frame: yield immediately as `Timeout` instead of stalling the
                // calling thread; skip host slot-wake while the off-main-thread lease owns pacing.
                drop(layer_guard);
                self.last_timeout.store(TIMEOUT_SLOT_BUSY, Ordering::Release);
                if !off_main {
                    self.arm_pace_wake(shared, target);
                }
                return none(crate::types::SurfaceStatus::Timeout, Some(shared.clone()));
            }
        }
        let Some((drawable, raw_texture)) = autoreleasepool(|| {
            let drawable = self.layer.next_drawable()?;
            let texture = drawable.texture();
            Some((drawable, texture))
        }) else {
            drop(layer_guard);
            self.last_timeout.store(TIMEOUT_NEXT_DRAWABLE_NIL, Ordering::Release);
            if !transaction
                && !off_main
                && let Some(shared) = &shared
                && let Some(target) = shared.oldest_in_flight_surface(surface_id)
            {
                self.arm_pace_wake(shared, target);
            }
            return none(crate::types::SurfaceStatus::Timeout, shared);
        };
        self.acquired_drawables.fetch_add(1, Ordering::AcqRel);
        let output_transaction = self.layer.presents_with_transaction();
        let output = MetalOutput {
            drawable: Some(drawable),
            transaction: output_transaction,
            surface_id,
            shared: shared.clone(),
            acquired_drawables: Some(Arc::clone(&self.acquired_drawables)),
            present_gate: Some((Arc::clone(&self.present_gate), present_generation)),
        };
        drop(layer_guard);
        if self.wake_armed.swap(false, Ordering::AcqRel)
            && let Some(shared) = &shared
        {
            shared.cancel_pace_wake(surface_id);
        }
        let raw = match &shared {
            Some(s) => s.pool.make_drawable_texture(raw_texture, format, usage, view_formats),
            None => Arc::new(TextureRaw::drawable(raw_texture, format, usage, view_formats)),
        };
        let texture = MetalTexture { raw, shared };
        (Some(texture), crate::types::SurfaceStatus::Good, output)
    }
}


/// Releases `CAMetalLayer` drawables while a surface is hidden or minimised, returning
/// `Some(true)` if a drawable is still checked out or in flight on the GPU, `Some(false)` when
/// fully cleared, or `None` when the native Metal surface is unavailable (`test-gpu-noop`).
#[doc(hidden)] pub fn release_surface_drawables(surface: &crate::Surface<'_>) -> Option<bool> {
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        Some(surface.raw.release_hidden_drawables())
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let _ = surface;
        None
    }
}

/// Restores `CAMetalLayer` drawables and re-enables presentation after
/// [`release_surface_drawables`].
#[doc(hidden)] pub fn restore_surface_drawables(surface: &crate::Surface<'_>, width: u32, height: u32) -> bool {
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        surface.raw.restore_hidden_drawables(width, height);
        true
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let _ = (surface, width, height);
        false
    }
}

/// Returns whether native Metal presentation is currently suppressed for `surface` (or `false`
/// on `test-gpu-noop`).
#[doc(hidden)] pub fn is_surface_present_suppressed(surface: &crate::Surface<'_>) -> bool {
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        surface.raw.present_gate.is_suppressed()
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let _ = surface;
        false
    }
}

/// Fast-path update of `max_in_flight` and `CAMetalLayer.maximumDrawableCount` for a
/// configured Rune native Metal surface without running a full `Surface::configure`.
pub fn set_surface_frame_latency(surface: &crate::Surface<'_>, max_in_flight: u32) -> bool {
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        surface.raw.set_frame_latency(max_in_flight)
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let _ = (surface, max_in_flight);
        false
    }
}

/// Sets an explicit host occlusion override on a native Metal surface (with or without a lease).
pub fn set_surface_host_occluded(surface: &crate::Surface<'_>, occluded: bool) -> bool {
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        surface.raw.set_host_occluded(occluded);
        true
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let _ = (surface, occluded);
        false
    }
}

/// Marks whether an exclusive off-main-thread `MetalSurfaceLease` currently owns `surface`.
pub fn set_surface_off_main_lease(surface: &crate::Surface<'_>, active: bool) -> bool {
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        surface.raw.set_off_main_lease(active);
        true
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let _ = (surface, active);
        false
    }
}
