//! Residency forwarders on [`Renderer`]: owner totals, and the opt-in `LayerSurfaces` breakdown
//! from the same walk.

use super::super::*;
use crate::render::residency::{LayerSurfacePools, ResidencyDetail, ResidencySample};

impl Renderer {
    #[inline]
    pub fn residency(&self) -> WindowResidency {
        self.core.residency()
    }

    #[inline]
    pub fn residency_snapshot(
        &self,
        window_id: u64,
        atlas: Option<&Atlas>,
        images: Option<&ImageAtlas>,
    ) -> WindowResidency {
        self.core.residency_snapshot(window_id, atlas, images)
    }

    /// [`Self::residency_snapshot`] plus its `LayerSurfaces` breakdown from the same walk.
    #[inline]
    pub fn residency_snapshot_with_layer_pools(
        &self,
        window_id: u64,
        atlas: Option<&Atlas>,
        images: Option<&ImageAtlas>,
    ) -> (WindowResidency, LayerSurfacePools) {
        self.core
            .residency_snapshot_with_layer_pools(window_id, atlas, images)
    }

    /// The `LayerSurfaces` breakdown alone. Pair it with owner totals only through
    /// [`Self::residency_snapshot_with_layer_pools`] or [`Self::residency_sample`]: two separate
    /// calls can describe two different samples.
    #[inline]
    pub fn layer_surface_pools(&self) -> LayerSurfacePools {
        self.core.layer_surface_pools()
    }

    /// One residency publication at `detail`, from a single walk.
    #[inline]
    pub fn residency_sample(
        &self,
        window_id: u64,
        atlas: Option<&Atlas>,
        images: Option<&ImageAtlas>,
        detail: ResidencyDetail,
    ) -> ResidencySample {
        self.core.residency_sample(window_id, atlas, images, detail)
    }
}
