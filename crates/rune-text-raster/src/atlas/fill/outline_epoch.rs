//! Track when unpinned outline records can be released without evicting their GPU masks.

use rune_core::machine::Effects;

use super::{
    OutlineEpochEffect, OutlineEpochEvent, OutlineEpochState, QUIET_TRIMS_BEFORE_RELEASE, Residency,
};
use crate::{Atlas, AtlasBacking};

impl OutlineEpochState {
    #[doc(hidden)] pub fn step(&mut self, event: OutlineEpochEvent) -> Effects<OutlineEpochEffect> {
        use OutlineEpochEvent as E;
        match (*self, event) {
            (_, E::Cleared) => {
                *self = Self::Empty;
                Effects::none()
            }
            (Self::Pinned, E::FillQueued | E::FillsDrained { .. }) => Effects::none(),
            (_, E::FillQueued) => {
                *self = Self::Filling;
                Effects::none()
            }
            (_, E::FillsDrained { has_records }) => {
                *self = if has_records { Self::Settled { idle_trims: 0 } } else { Self::Empty };
                Effects::none()
            }
            (_, E::BeginFrame { pinned: true, .. }) => {
                *self = Self::Pinned;
                Effects::none()
            }
            (_, E::BeginFrame { pinned: false, has_pending: true, .. }) => {
                *self = Self::Filling;
                Effects::none()
            }
            (_, E::BeginFrame { pinned: false, has_pending: false, has_records: false }) => {
                *self = Self::Empty;
                Effects::none()
            }
            (Self::Settled { .. }, E::BeginFrame { pinned: false, has_pending: false, has_records: true }) => {
                Effects::none()
            }
            (Self::Empty | Self::Filling | Self::Pinned, E::BeginFrame { pinned: false, has_pending: false, has_records: true }) => {
                *self = Self::Settled { idle_trims: 0 };
                Effects::none()
            }
            (Self::Settled { idle_trims }, E::TrimUnused { can_release: true }) => {
                let next = idle_trims.saturating_add(1);
                if next >= QUIET_TRIMS_BEFORE_RELEASE {
                    *self = Self::Empty;
                    Effects::one(OutlineEpochEffect::PromoteAndRelease)
                } else {
                    *self = Self::Settled { idle_trims: next };
                    Effects::none()
                }
            }
            (Self::Settled { .. }, E::Rest { can_release: true }) => {
                *self = Self::Empty;
                Effects::one(OutlineEpochEffect::PromoteAndRelease)
            }
            (Self::Empty | Self::Filling | Self::Pinned | Self::Settled { .. }, E::TrimUnused { .. } | E::Rest { .. }) => {
                Effects::none()
            }
        }
    }
}

impl Atlas {
    fn can_promote_gpu_outlines(&self) -> bool {
        !cfg!(target_arch = "wasm32")
            && self.backing == AtlasBacking::Gpu
            && self.outlines.backing() == crate::outline::OutlineBacking::Gpu
            && !self.has_pending_fills()
            && !self.outlines.has_dirty_texels()
            && self.outlines.diagram_texels_used() == 0
    }

    fn can_release_settled_outlines(&self) -> bool {
        self.can_promote_gpu_outlines()
            && self.outlines.rows() > crate::outline::OutlineStore::MIN_ROWS
    }

    /// Legacy test/caller wrapper pinning both pages and outlines when `pinned_mask != 0`.
    #[cfg_attr(not(test), allow(dead_code))]
    #[doc(hidden)] pub fn begin_frame(&mut self, pinned_mask: u32) {
        self.begin_frame_with_pins(pinned_mask, pinned_mask != 0);
    }

    /// Resets `OutlineStore` on hard overflow (`self.full`), promotes settled GPU-backed fills
    /// without eviction when `OutlineStore` exceeds `ACTIVE_SOFT_ROWS` on an unpinned frame, and
    /// steps `outline_epoch`.
    #[doc(hidden)] pub fn begin_outline_frame(&mut self, pin_outlines: bool) {
        if self.outlines.begin_frame(pin_outlines) {
            self.forget_outline_records();
        } else if !pin_outlines
            && self.outlines.exceeds_active_soft_rows()
            && self.can_promote_gpu_outlines()
            && self.promote_settled_outlines()
        {
            self.step_outline_epoch(OutlineEpochEvent::Cleared);
        }
        self.step_outline_epoch(OutlineEpochEvent::BeginFrame {
            pinned: pin_outlines,
            has_pending: self.has_pending_fills(),
            has_records: self.outlines.has_records(),
        });
    }

    #[doc(hidden)] pub fn step_outline_epoch(&mut self, event: OutlineEpochEvent) {
        for effect in self.outline_epoch.step(event) {
            match effect {
                OutlineEpochEffect::PromoteAndRelease => {
                    if !self.promote_settled_outlines() {
                        self.outline_epoch = OutlineEpochState::Filling;
                    }
                }
            }
        }
    }

    /// Advances the outline epoch machine on periodic active `trim_unused`.
    #[doc(hidden)] pub fn trim_settled_outlines(&mut self) {
        let can_release = self.can_release_settled_outlines();
        self.step_outline_epoch(OutlineEpochEvent::TrimUnused { can_release });
    }

    /// Ensures `OutlineStore` uses [`crate::outline::OutlineBacking::Cpu`] (for software GPU
    /// adapters such as WARP that fill Windfoil masks on CPU). When switching `Gpu -> Cpu` had to
    /// clear already-dropped CPU texels, forgets stale GPU-only outline masks so glyphs re-extract
    /// cleanly on the next frame and returns `true`.
    #[doc(hidden)]
    pub fn ensure_cpu_outlines(&mut self) -> bool {
        if self.outlines.backing() == crate::outline::OutlineBacking::Cpu {
            return false;
        }
        if self.outlines.set_backing(crate::outline::OutlineBacking::Cpu) {
            self.forget_outline_masks();
            true
        } else {
            false
        }
    }

    /// Immediately promotes settled GPU-resident masks and releases `OutlineStore` on idle
    /// `rest()` when eligible.
    #[doc(hidden)] pub fn rest_outlines(&mut self) {
        let can_release = self.can_release_settled_outlines();
        self.step_outline_epoch(OutlineEpochEvent::Rest { can_release });
    }

    fn promote_settled_outlines(&mut self) -> bool {
        if self.has_pending_fills()
            || self.map.values().any(|r| matches!(r, Residency::Pending(..)))
        {
            return false;
        }
        let mut any_gpu_only = false;
        for entry in self.map.values_mut() {
            match *entry {
                Residency::Filled(g, _) => {
                    *entry = Residency::GpuMask(g);
                    any_gpu_only = true;
                }
                Residency::GpuMask(_) => {
                    any_gpu_only = true;
                }
                Residency::Blank | Residency::Uploaded(_) | Residency::Pending(..) => {}
            }
        }
        self.set_outline_fills(any_gpu_only);
        self.outlines.release_keeping_backing();
        true
    }
}
