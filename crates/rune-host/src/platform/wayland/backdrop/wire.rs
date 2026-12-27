//! Wayland wire backend for behind-window blur (`ext_background_effect_v1` and
//! `org_kde_kwin_blur_manager`) on winit's shared `wl_display`.
//!
//! Shares the per-display `SharedGlobals` registry, `wl_compositor`, and lazily bound blur
//! manager across all transparent Wayland toplevel windows and layer-shell overlays on the same
//! `wl_display`, with zero background threads: runtime `capabilities` events arrive on the shared
//! globals `EventQueue` and wake winit through `window::wayland_wake`.

use std::sync::Arc;

use rune_wayland::backend::ObjectId;
use rune_wayland::Proxy;
use rune_wayland::protocol::wl_region::WlRegion;
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1;
#[cfg(feature = "kde-blur")]
use rune_wayland::plasma::blur::client::org_kde_kwin_blur::OrgKdeKwinBlur;
use winit::raw_window_handle::{RawDisplayHandle, RawWindowHandle};

use super::policy::{BlurSync, SurfaceBlurTracker, WaylandBackdropInputs, WaylandBlurSeam};
use super::region::{BlurRegion, RegionRect, RegionSpec, build_elements_region};
use crate::platform::layer_shell::{SharedGlobals, SharedGlobalsHandle};

struct RealBlurSeam<'a> {
    globals: &'a SharedGlobals,
    surface: &'a WlSurface,
    ext_surface: &'a mut Option<ExtBackgroundEffectSurfaceV1>,
    #[cfg(feature = "kde-blur")]
    kde_blur: &'a mut Option<OrgKdeKwinBlur>,
}

impl WaylandBlurSeam for RealBlurSeam<'_> {
    type Region = WlRegion;

    fn create_region(&mut self) -> Option<Self::Region> {
        self.globals.create_blur_region()
    }

    fn region_add(&mut self, region: &Self::Region, rect: RegionRect) {
        region.add(rect.x, rect.y, rect.width, rect.height);
    }

    fn region_destroy(&mut self, region: Self::Region) {
        region.destroy();
    }

    fn ext_get_background_effect(&mut self) -> bool {
        let Some(effect) = self.globals.ext_get_background_effect(self.surface) else {
            return false;
        };
        *self.ext_surface = Some(effect);
        true
    }

    fn ext_set_blur_region(&mut self, region: Option<&Self::Region>) {
        if let Some(effect) = self.ext_surface.as_ref() {
            effect.set_blur_region(region);
        }
    }

    fn ext_destroy_effect(&mut self) {
        if let Some(effect) = self.ext_surface.take() {
            effect.destroy();
        }
    }

    fn kde_create(&mut self) -> bool {
        #[cfg(feature = "kde-blur")]
        {
            let Some(blur) = self.globals.kde_create_blur(self.surface) else {
                return false;
            };
            *self.kde_blur = Some(blur);
            true
        }
        #[cfg(not(feature = "kde-blur"))]
        {
            false
        }
    }

    fn kde_set_region(&mut self, region: Option<&Self::Region>) {
        #[cfg(feature = "kde-blur")]
        if let Some(blur) = self.kde_blur.as_ref() {
            blur.set_region(region);
        }
        #[cfg(not(feature = "kde-blur"))]
        let _ = region;
    }

    fn kde_commit(&mut self) {
        #[cfg(feature = "kde-blur")]
        if let Some(blur) = self.kde_blur.as_ref() {
            blur.commit();
        }
    }

    fn kde_unset(&mut self) {
        #[cfg(feature = "kde-blur")]
        self.globals.kde_unset_blur(self.surface);
    }

    fn kde_release(&mut self) {
        #[cfg(feature = "kde-blur")]
        if let Some(blur) = self.kde_blur.take() {
            blur.release();
        }
    }
}

/// Per-surface Wayland blur controller attached to one live `wl_surface` (either a winit
/// toplevel window or a `LayerSurface` overlay).
///
/// Must be dropped strictly before the owning `wl_surface` drops (stored in `Win::native` for
/// toplevel windows and in `Live` before `backing` for overlays) so per-surface blur proxies are
/// destroyed before `wl_surface.destroy()`.
#[doc(hidden)] pub struct SurfaceBlur {
    globals: Arc<SharedGlobals>,
    surface: Option<WlSurface>,
    ext_surface: Option<ExtBackgroundEffectSurfaceV1>,
    #[cfg(feature = "kde-blur")]
    kde_blur: Option<OrgKdeKwinBlur>,
    tracker: SurfaceBlurTracker,
    last_capability_gen: u64,
}

impl SurfaceBlur {
    /// Attaches to a winit `Window`'s `wl_surface`, reusing the display's `SharedGlobals` and
    /// binding the compositor's blur manager once per display. Returns `None` off Wayland or on
    /// display error.
    #[doc(hidden)] pub fn for_window(window: &winit::window::Window) -> Option<Self> {
        use winit::platform::wayland::WindowExtWayland;
        use raw_window_handle::WaylandDisplayHandle;
        let display_ptr = window.wayland_display_ptr()?;
        let wl_surface = window.wayland_surface()?;
        let globals = SharedGlobals::acquire_display(WaylandDisplayHandle::new(display_ptr))?;
        let surface = WlSurface::from_id(globals.conn(), wl_surface.id()).ok()?;
        let last_capability_gen = globals.ensure_blur_bound();
        Some(Self {
            globals,
            surface: Some(surface),
            ext_surface: None,
            #[cfg(feature = "kde-blur")]
            kde_blur: None,
            tracker: SurfaceBlurTracker::default(),
            last_capability_gen,
        })
    }

    /// Attaches to raw Wayland `(wl_display, wl_surface)` handles (used by both winit windows
    /// and `LayerSurface` overlays).
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn from_raw_handles(
        display: RawDisplayHandle,
        window: RawWindowHandle,
    ) -> Option<Self> {
        let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(handle)) =
            (display, window)
        else {
            return None;
        };
        let globals = SharedGlobals::acquire_display(display)?;
        // SAFETY: `handle.surface` is a live `wl_surface` owned by winit or `LayerSurface`,
        // and `SurfaceBlur` drops strictly before that owner drops.
        let id =
            unsafe { ObjectId::from_ptr(WlSurface::interface(), handle.surface.as_ptr().cast()) }
                .ok()?;
        let surface = WlSurface::from_id(globals.conn(), id).ok()?;
        let last_capability_gen = globals.ensure_blur_bound();
        Some(Self {
            globals,
            surface: Some(surface),
            ext_surface: None,
            #[cfg(feature = "kde-blur")]
            kde_blur: None,
            tracker: SurfaceBlurTracker::default(),
            last_capability_gen,
        })
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn surface_id(&self) -> Option<u32> {
        self.surface.as_ref().map(|s| s.id().protocol_id())
    }

    /// Returns a lightweight handle that keeps this display's shared Wayland globals alive across
    /// overlay hide/show cycles without retaining any per-surface resources.
    #[doc(hidden)] pub fn globals_handle(&self) -> SharedGlobalsHandle {
        self.globals.handle()
    }

    /// Dispatches any queued events on the shared display globals and returns `true` if the
    /// compositor's blur capability changed since this surface last synced.
    #[doc(hidden)] pub fn poll_capability_change(&mut self) -> bool {
        let (_, capability_gen) = self.globals.dispatch_blur();
        capability_gen != self.last_capability_gen
    }

    /// Whether the shared blur controller needs winit's `wake_on_wayland_read` flag enabled to
    /// deliver runtime `ext_background_effect_manager_v1.capabilities` updates.
    #[doc(hidden)] pub fn needs_wake_on_read(&self) -> bool {
        self.surface.is_some() && self.globals.blur_needs_wake_on_read()
    }

    /// Syscall-free check for whether the shared display globals queue already has unread events
    /// or an unsynced blur capability change for this surface.
    #[doc(hidden)] pub fn has_pending_events(&self) -> bool {
        self.surface.is_some() && self.globals.blur_has_pending_events(self.last_capability_gen)
    }

    /// Synchronizes this surface's compositor capability, whole-surface backdrop, and (once this
    /// surface has presented its first frame) per-element `El::system_material` blur state.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn sync_backdrop(
        &mut self,
        requested: crate::WindowBackdrop,
        transparent: bool,
        alpha_mode: Option<rune_gpu::CompositeAlphaMode>,
        cpu_painter: bool,
        region_spec: RegionSpec,
        materials: &[rune_el::runtime_pods::system_material::WaylandMaterialBlur],
        has_materials: bool,
        window_scale: f32,
        is_overlay: bool,
        force_reapply: bool,
    ) -> BlurSync {
        self.sync_inner(
            requested,
            transparent,
            alpha_mode,
            cpu_painter,
            region_spec,
            materials,
            has_materials,
            window_scale,
            is_overlay,
            force_reapply,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn sync_inner(
        &mut self,
        requested: crate::WindowBackdrop,
        transparent: bool,
        alpha_mode: Option<rune_gpu::CompositeAlphaMode>,
        cpu_painter: bool,
        region_spec: RegionSpec,
        materials: &[rune_el::runtime_pods::system_material::WaylandMaterialBlur],
        has_materials: bool,
        window_scale: f32,
        is_overlay: bool,
        force_reapply: bool,
        presenting_frame: bool,
    ) -> BlurSync {
        let Some(surface) = self.surface.as_ref() else {
            return BlurSync {
                active: crate::WindowBackdrop::None,
                supported_mask: 0,
                material_blur_enabled: false,
                opaque_fallback: super::policy::needs_opaque_fallback(
                    is_overlay,
                    transparent,
                    requested,
                    crate::WindowBackdrop::None,
                ),
                needs_commit: false,
            };
        };
        let env_mode = crate::app::shell_hooks::MaterialMode::from_env();
        let material_region = if (presenting_frame || self.tracker.accepts_backdrop_materials())
            && requested == crate::WindowBackdrop::None
            && env_mode != crate::app::shell_hooks::MaterialMode::Off
        {
            build_elements_region(materials, has_materials, window_scale, region_spec.logical_size)
        } else {
            BlurRegion::Empty
        };
        let (protocol, capability_gen) = self.globals.dispatch_blur();
        self.last_capability_gen = capability_gen;
        let inputs = WaylandBackdropInputs {
            requested,
            is_wayland: true,
            transparent,
            alpha_mode,
            cpu_painter,
            protocol,
        };
        let mut seam = RealBlurSeam {
            globals: &self.globals,
            surface,
            ext_surface: &mut self.ext_surface,
            #[cfg(feature = "kde-blur")]
            kde_blur: &mut self.kde_blur,
        };
        let outcome = if presenting_frame {
            self.tracker.sync_frame_materials(
                inputs,
                region_spec,
                material_region,
                env_mode,
                is_overlay,
                &mut seam,
            )
        } else {
            self.tracker.sync_backdrop(
                inputs,
                region_spec,
                material_region,
                env_mode,
                is_overlay,
                force_reapply,
                &mut seam,
            )
        };
        if outcome.needs_commit {
            self.globals.flush_blur();
        }
        outcome
    }

    /// Pre-present per-frame sync for `El::system_material` blur regions when
    /// `WindowBackdrop::None` is active. Zero allocations and zero Wayland calls when idle
    /// with no active blur or when the quantized logical region is unchanged.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn sync_frame_materials(
        &mut self,
        requested: crate::WindowBackdrop,
        transparent: bool,
        alpha_mode: Option<rune_gpu::CompositeAlphaMode>,
        cpu_painter: bool,
        physical_size: (u32, u32),
        window_scale: f32,
        materials: &[rune_el::runtime_pods::system_material::WaylandMaterialBlur],
        has_materials: bool,
        is_overlay: bool,
    ) {
        self.tracker.note_frame_presented();
        if requested != crate::WindowBackdrop::None {
            return;
        }
        if !has_materials && materials.is_empty() && !self.tracker.is_active() {
            return;
        }
        let region_spec = RegionSpec::from_surface(physical_size, window_scale, 0.0);
        let _ = self.sync_inner(
            requested,
            transparent,
            alpha_mode,
            cpu_painter,
            region_spec,
            materials,
            has_materials,
            window_scale,
            is_overlay,
            false,
            true,
        );
    }

    /// Destroys any active per-surface blur object immediately and marks this surface closed so
    /// subsequent calls cannot send requests against a dead `wl_surface`.
    #[doc(hidden)] pub fn mark_closed(&mut self) {
        let Some(surface) = self.surface.take() else {
            return;
        };
        if self.globals.is_dead() {
            std::mem::forget(surface);
            std::mem::forget(self.ext_surface.take());
            #[cfg(feature = "kde-blur")]
            std::mem::forget(self.kde_blur.take());
            return;
        }
        let mut seam = RealBlurSeam {
            globals: &self.globals,
            surface: &surface,
            ext_surface: &mut self.ext_surface,
            #[cfg(feature = "kde-blur")]
            kde_blur: &mut self.kde_blur,
        };
        let mut flushed = self.tracker.close(&mut seam);
        if let Some(effect) = self.ext_surface.take() {
            effect.destroy();
            flushed = true;
        }
        #[cfg(feature = "kde-blur")]
        if let Some(blur) = self.kde_blur.take() {
            blur.release();
            flushed = true;
        }
        if flushed {
            self.globals.flush_blur();
        }
    }
}

impl Drop for SurfaceBlur {
    fn drop(&mut self) {
        self.mark_closed();
    }
}
