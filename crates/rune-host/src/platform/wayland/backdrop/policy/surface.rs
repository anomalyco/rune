use super::super::region::{BlurRegion, RegionSpec, build_blur_region_rects};
use super::{
    BlurState, BlurSync, CompositorProtocol, SurfaceBlurTracker, SurfacePhase, WaylandBackdropInputs,
    WaylandBlurSeam, eligible_backdrop, needs_opaque_fallback, should_enable_wayland_blur_materials,
    supported_mask,
};
use crate::WindowBackdrop;
use crate::app::shell_hooks::MaterialMode;

impl SurfaceBlurTracker {
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn state(&self) -> &BlurState {
        &self.state
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn phase(&self) -> SurfacePhase {
        self.phase
    }

    /// True when a per-surface blur object is currently live on the compositor.
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn is_active(&self) -> bool {
        matches!(self.state, BlurState::ActiveExt { .. } | BlurState::ActiveKde { .. })
    }

    /// True once this surface has presented at least one frame and non-present backdrop syncs
    /// may read `PaintState` material records belonging to it.
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn accepts_backdrop_materials(&self) -> bool {
        matches!(self.phase, SurfacePhase::Presented)
    }

    /// Records that this surface is presenting (or has presented) a frame built for it.
    #[inline]
    #[doc(hidden)] pub fn note_frame_presented(&mut self) {
        self.phase = SurfacePhase::Presented;
    }

    /// Synchronizes whole-surface blur protocol state without per-element materials.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn sync<S: WaylandBlurSeam>(
        &mut self,
        inputs: WaylandBackdropInputs,
        region_spec: RegionSpec,
        is_overlay: bool,
        force_reapply: bool,
        seam: &mut S,
    ) -> BlurSync {
        self.sync_with_materials(
            inputs,
            region_spec,
            BlurRegion::Empty,
            MaterialMode::Synced,
            is_overlay,
            force_reapply,
            seam,
        )
    }

    /// Synchronizes capability, whole-surface `WindowBackdrop::Blur`, and—once this surface has
    /// presented its first frame—per-element `material_region`.
    ///
    /// While `SurfacePhase::AwaitingFirstFrame`, per-element `material_region` is ignored so
    /// stale or hidden-build material state never creates or updates a blur proxy ahead of the
    /// new surface's first presented frame.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn sync_backdrop<S: WaylandBlurSeam>(
        &mut self,
        inputs: WaylandBackdropInputs,
        whole_surface_spec: RegionSpec,
        material_region: BlurRegion,
        env_mode: MaterialMode,
        is_overlay: bool,
        force_reapply: bool,
        seam: &mut S,
    ) -> BlurSync {
        let materials = match self.phase {
            SurfacePhase::AwaitingFirstFrame => BlurRegion::Empty,
            SurfacePhase::Presented => material_region,
        };
        self.sync_with_materials(
            inputs,
            whole_surface_spec,
            materials,
            env_mode,
            is_overlay,
            force_reapply,
            seam,
        )
    }

    /// Pre-present frame sync on this surface: marks the surface `Presented` and applies
    /// `material_region` when `WindowBackdrop::None` is active.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn sync_frame_materials<S: WaylandBlurSeam>(
        &mut self,
        inputs: WaylandBackdropInputs,
        whole_surface_spec: RegionSpec,
        material_region: BlurRegion,
        env_mode: MaterialMode,
        is_overlay: bool,
        seam: &mut S,
    ) -> BlurSync {
        self.note_frame_presented();
        self.sync_with_materials(
            inputs,
            whole_surface_spec,
            material_region,
            env_mode,
            is_overlay,
            false,
            seam,
        )
    }

    /// Synchronizes blur protocol state on this surface against whole-surface `inputs` and
    /// per-element `material_region` (`WindowBackdrop::Blur` takes precedence).
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn sync_with_materials<S: WaylandBlurSeam>(
        &mut self,
        inputs: WaylandBackdropInputs,
        whole_surface_spec: RegionSpec,
        material_region: BlurRegion,
        env_mode: MaterialMode,
        is_overlay: bool,
        force_reapply: bool,
        seam: &mut S,
    ) -> BlurSync {
        let supported = supported_mask(inputs);
        if self.state == BlurState::Closed {
            return BlurSync {
                active: WindowBackdrop::None,
                supported_mask: 0,
                material_blur_enabled: false,
                opaque_fallback: needs_opaque_fallback(
                    is_overlay,
                    inputs.transparent,
                    inputs.requested,
                    WindowBackdrop::None,
                ),
                needs_commit: false,
            };
        }

        let whole_target = eligible_backdrop(inputs);
        let mut needs_commit = false;

        let active = match whole_target {
            Some(WindowBackdrop::Blur) => {
                if whole_surface_spec.is_empty() {
                    // Never send an empty wl_region for a temporary 0x0 size; keep any active
                    // whole-surface blur untouched until a valid size arrives.
                    match &self.state {
                        BlurState::ActiveExt { applied: BlurRegion::WholeSurface(_) }
                        | BlurState::ActiveKde { applied: BlurRegion::WholeSurface(_) } => {
                            WindowBackdrop::Blur
                        }
                        _ => WindowBackdrop::None,
                    }
                } else {
                    let applied = self.apply_region(
                        inputs.protocol,
                        BlurRegion::WholeSurface(whole_surface_spec),
                        force_reapply,
                        seam,
                        &mut needs_commit,
                    );
                    if applied { WindowBackdrop::Blur } else { WindowBackdrop::None }
                }
            }
            _ => {
                let mat_enabled = should_enable_wayland_blur_materials(
                    inputs,
                    WindowBackdrop::None,
                    env_mode,
                );
                if mat_enabled && !matches!(material_region, BlurRegion::Empty) {
                    let _ = self.apply_region(
                        inputs.protocol,
                        material_region,
                        force_reapply,
                        seam,
                        &mut needs_commit,
                    );
                } else {
                    needs_commit = self.deactivate(seam);
                }
                WindowBackdrop::None
            }
        };

        let material_blur_enabled =
            should_enable_wayland_blur_materials(inputs, active, env_mode);
        let opaque_fallback =
            needs_opaque_fallback(is_overlay, inputs.transparent, inputs.requested, active);
        BlurSync {
            active,
            supported_mask: supported,
            material_blur_enabled,
            opaque_fallback,
            needs_commit,
        }
    }

    /// Destroys any active per-surface blur object and marks the surface closed so later calls
    /// never touch a destroyed `wl_surface`. Returns `true` if a wire destroy/unset request was
    /// emitted.
    #[doc(hidden)] pub fn close<S: WaylandBlurSeam>(&mut self, seam: &mut S) -> bool {
        if self.state == BlurState::Closed {
            return false;
        }
        let sent = self.deactivate(seam);
        self.state = BlurState::Closed;
        sent
    }

    fn apply_region<S: WaylandBlurSeam>(
        &mut self,
        protocol: CompositorProtocol,
        region: BlurRegion,
        force_reapply: bool,
        seam: &mut S,
        needs_commit: &mut bool,
    ) -> bool {
        match protocol {
            CompositorProtocol::ExtBackgroundEffect { blur_capable: true } => {
                self.sync_ext(region, force_reapply, seam, needs_commit)
            }
            CompositorProtocol::KdeKwinBlur => {
                self.sync_kde(region, force_reapply, seam, needs_commit)
            }
            CompositorProtocol::ExtBackgroundEffect { blur_capable: false }
            | CompositorProtocol::None => {
                *needs_commit |= self.deactivate(seam);
                false
            }
        }
    }

    fn deactivate<S: WaylandBlurSeam>(&mut self, seam: &mut S) -> bool {
        match self.state {
            BlurState::ActiveExt { .. } => {
                seam.ext_destroy_effect();
                self.state = BlurState::Inactive;
                true
            }
            BlurState::ActiveKde { .. } => {
                seam.kde_unset();
                seam.kde_release();
                self.state = BlurState::Inactive;
                true
            }
            BlurState::Inactive | BlurState::Closed => false,
        }
    }

    fn sync_ext<S: WaylandBlurSeam>(
        &mut self,
        desired: BlurRegion,
        force_reapply: bool,
        seam: &mut S,
        needs_commit: &mut bool,
    ) -> bool {
        match &self.state {
            BlurState::ActiveExt { applied } if !force_reapply && *applied == desired => {
                return true;
            }
            BlurState::ActiveKde { .. } => {
                *needs_commit |= self.deactivate(seam);
            }
            BlurState::Inactive | BlurState::ActiveExt { .. } | BlurState::Closed => {}
        }

        let rects = build_blur_region_rects(&desired);
        let effective = match desired {
            BlurRegion::Elements(_) if rects.is_empty() => BlurRegion::Elements(Vec::new()),
            BlurRegion::WholeSurface(_) | BlurRegion::Empty if rects.is_empty() => {
                *needs_commit |= self.deactivate(seam);
                return false;
            }
            other => other,
        };
        if !force_reapply
            && matches!(&self.state, BlurState::ActiveExt { applied } if *applied == effective)
        {
            return true;
        }
        let Some(region) = seam.create_region() else {
            return matches!(self.state, BlurState::ActiveExt { .. });
        };
        for rect in rects {
            seam.region_add(&region, rect);
        }
        if matches!(self.state, BlurState::Inactive) && !seam.ext_get_background_effect() {
            seam.region_destroy(region);
            return false;
        }
        seam.ext_set_blur_region(Some(&region));
        seam.region_destroy(region);
        self.state = BlurState::ActiveExt { applied: effective };
        *needs_commit = true;
        true
    }

    fn sync_kde<S: WaylandBlurSeam>(
        &mut self,
        desired: BlurRegion,
        force_reapply: bool,
        seam: &mut S,
        needs_commit: &mut bool,
    ) -> bool {
        match &self.state {
            BlurState::ActiveKde { applied } => {
                if !force_reapply && *applied == desired {
                    return true;
                }
                // Under `org_kde_kwin_blur`, `set_region(None)` blurs the entire square surface
                // dynamically, so a square-to-square whole-surface resize needs no wire traffic.
                if !force_reapply && applied.is_kde_full_surface() && desired.is_kde_full_surface() {
                    self.state = BlurState::ActiveKde { applied: desired };
                    return true;
                }
            }
            BlurState::ActiveExt { .. } => {
                *needs_commit |= self.deactivate(seam);
            }
            BlurState::Inactive | BlurState::Closed => {}
        }

        if desired.is_kde_full_surface() {
            let creating = matches!(self.state, BlurState::Inactive);
            if creating && !seam.kde_create() {
                return false;
            }
            seam.kde_set_region(None);
            seam.kde_commit();
            self.state = BlurState::ActiveKde { applied: desired };
            *needs_commit = true;
            return true;
        }

        let rects = build_blur_region_rects(&desired);
        if rects.is_empty() {
            *needs_commit |= self.deactivate(seam);
            return false;
        }
        let creating = matches!(self.state, BlurState::Inactive);
        if creating && !seam.kde_create() {
            return false;
        }
        let Some(region) = seam.create_region() else {
            if creating {
                seam.kde_unset();
                seam.kde_release();
                self.state = BlurState::Inactive;
                *needs_commit = true;
                return false;
            }
            return true;
        };
        for rect in rects {
            seam.region_add(&region, rect);
        }
        seam.kde_set_region(Some(&region));
        seam.kde_commit();
        seam.region_destroy(region);
        self.state = BlurState::ActiveKde { applied: desired };
        *needs_commit = true;
        true
    }
}
