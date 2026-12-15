//! Track when unpinned outline records can be released without evicting their GPU masks.

use rune_core::machine::Effects;

use super::{
    OutlineEpochEffect, OutlineEpochEvent, OutlineEpochState, QUIET_TRIMS_BEFORE_RELEASE, Residency,
};
use crate::{Atlas, AtlasBacking};

impl OutlineEpochState {
    pub(crate) fn step(&mut self, event: OutlineEpochEvent) -> Effects<OutlineEpochEffect> {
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
            && !crate::fill_bench::is_recording()
            && (self.outlines.support() == crate::outline::Support::Drawn
                || (self.outlines.backing() == crate::outline::OutlineBacking::Gpu
                    && self.outlines.support() != crate::outline::Support::MasksOnly))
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
    pub(crate) fn begin_frame(&mut self, pinned_mask: u32) {
        self.begin_frame_with_pins(pinned_mask, pinned_mask != 0);
    }

    /// Resets `OutlineStore` on hard overflow (`self.full`), promotes settled GPU-backed fills
    /// without eviction when `OutlineStore` exceeds `ACTIVE_SOFT_ROWS` on an unpinned frame, and
    /// steps `outline_epoch`.
    pub(in crate::atlas) fn begin_outline_frame(&mut self, pin_outlines: bool) {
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

    pub(crate) fn step_outline_epoch(&mut self, event: OutlineEpochEvent) {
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
    pub(in crate::atlas) fn trim_settled_outlines(&mut self) {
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
    pub(crate) fn rest_outlines(&mut self) {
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

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::atlas::GlyphKey;
    use crate::atlas::fill::Fill;
    use crate::outline::{OutlineBacking, OutlineStore, Support};

    fn key(glyph: u32) -> GlyphKey {
        GlyphKey::new(1, 0, glyph, 16f32.to_bits(), 0, 0, 0, 0, 0, 0, false)
    }

    fn dummy_fill(record: u32) -> Fill {
        Fill { record, hint: 0, scale: 1.0, radius: 0.0, pen: [0.0, 0.0], coverage: 0 }
    }

    fn populate_rows(atlas: &mut Atlas, target_rows: u32) {
        let mut i = 1u32;
        while atlas.outlines.rows() < target_rows {
            let at = atlas.outlines.hint([i as f64, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
            assert_ne!(at, 0);
            i += 1;
        }
    }

    #[test]
    fn apple_silicon_cpu_backed_drawn_outlines_promote_on_rest_while_masks_only_stays_excluded() {
        // Apple Silicon Metal: AtlasBacking::Gpu + OutlineBacking::Cpu + Support::Drawn.
        let mut apple = Atlas::new();
        apple.set_backing(AtlasBacking::Gpu);
        apple.outlines.set_support(Support::Drawn);
        assert_eq!(apple.outlines.backing(), OutlineBacking::Cpu);
        populate_rows(&mut apple, OutlineStore::MIN_ROWS + 2);
        apple.outlines.drain_dirty_rects(|_, _, _, _, _| {});
        let g = apple.reserve(key(1), 16, 16, 0, 12, dummy_fill(1)).expect("reserved");
        assert_eq!(apple.take_fills().len(), 1);
        assert!(matches!(apple.map[&key(1)], Residency::Filled(..)));

        apple.rest_outlines();
        assert_eq!(apple.outlines.rows(), 0, "Apple Silicon rest must release OutlineStore rows");
        assert!(!apple.outlines.has_records());
        assert_eq!(apple.outlines.backing(), OutlineBacking::Cpu);
        assert!(matches!(
            apple.map[&key(1)],
            Residency::GpuMask(m) if (m.x, m.y, m.w, m.h, m.page) == (g.x, g.y, g.w, g.h, g.page)
        ));

        // Software MasksOnly and Untried/Unavailable with OutlineBacking::Cpu stay excluded.
        for support in [Support::MasksOnly, Support::Untried, Support::Unavailable] {
            let mut sw = Atlas::new();
            sw.set_backing(AtlasBacking::Gpu);
            sw.outlines.set_support(support);
            assert_eq!(sw.outlines.backing(), OutlineBacking::Cpu);
            populate_rows(&mut sw, OutlineStore::MIN_ROWS + 2);
            sw.outlines.drain_dirty_rects(|_, _, _, _, _| {});
            let _ = sw.reserve(key(2), 16, 16, 0, 12, dummy_fill(1)).expect("reserved");
            assert_eq!(sw.take_fills().len(), 1);
            sw.rest_outlines();
            assert!(
                sw.outlines.rows() > OutlineStore::MIN_ROWS,
                "{support:?} with Cpu outlines must not promote or drop OutlineStore"
            );
            assert!(matches!(sw.map[&key(2)], Residency::Filled(..)));
        }
    }
}
