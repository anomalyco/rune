//! Metal purgeable-state and idle spare-buffer relief helpers for [`super::Renderer`] at rest.
//!
//! Marks idle/drained layer pool textures (`Layers::retained`, `Layers::tiled.retained`,
//! `Layers::spare`) as [`rune_gpu::PurgeableState::Volatile`] on Apple Metal so XNU stops
//! charging their backing pages to `phys_footprint`, re-promotes any retained/spare pool back to
//! `NonVolatile` (evicting targets whose backing pages were reclaimed as `PurgeableState::Empty`
//! so purged textures never draw garbage), and flushes idle Metal `Store::spares` non-blockingly.

#![forbid(unsafe_code)]

use rune_gpu::{PurgeableState, set_texture_purgeable};

use super::super::{Renderer, Target};

/// Outcome of re-promoting a cached or spare layer target from `Volatile` to `NonVolatile`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LayerPromote {
    /// Backing storage is intact (or backend does not support purgeable textures).
    Intact,
    /// Backing storage was reclaimed by the OS (`PurgeableState::Empty`); target must be dropped.
    Purged,
}

/// Classifies the previous [`PurgeableState`] returned by promoting a layer texture to
/// `NonVolatile`.
#[inline]
pub(crate) const fn classify_layer_promotion(prev: Option<PurgeableState>) -> LayerPromote {
    match prev {
        Some(PurgeableState::Empty) => LayerPromote::Purged,
        Some(PurgeableState::KeepCurrent | PurgeableState::NonVolatile | PurgeableState::Volatile)
        | None => LayerPromote::Intact,
    }
}

/// Marks a layer target's backing texture `Volatile` on Apple Metal backends (no-op elsewhere).
#[inline]
pub(crate) fn mark_target_volatile(target: &Target) {
    let _ = set_texture_purgeable(&target.texture, PurgeableState::Volatile);
}

/// Promotes a layer target's backing texture back to `NonVolatile` using `promote`.
#[inline]
pub(crate) fn promote_target_with(
    target: &Target,
    promote: impl FnOnce(&wgpu::Texture) -> Option<PurgeableState>,
) -> LayerPromote {
    classify_layer_promotion(promote(&target.texture))
}

/// Re-promotes every retained and spare target in `retained` and `spare` to `NonVolatile`,
/// dropping any target the OS purged (`Empty`) and removing evicted cache nodes from `resident`.
/// Returns the number of purged targets discarded.
pub(crate) fn promote_pool_with(
    retained: &mut Vec<Target>,
    spare: &mut Vec<Target>,
    resident: &mut std::collections::HashMap<u64, u64>,
    mut promote: impl FnMut(&wgpu::Texture) -> Option<PurgeableState>,
) -> usize {
    let mut purged = 0usize;
    retained.retain(|t| {
        if promote_target_with(t, &mut promote) == LayerPromote::Purged {
            if let Some((node, _)) = t.cache {
                resident.remove(&node);
            }
            purged += 1;
            false
        } else {
            true
        }
    });
    spare.retain(|t| {
        if promote_target_with(t, &mut promote) == LayerPromote::Purged {
            purged += 1;
            false
        } else {
            true
        }
    });
    purged
}

/// Marks every target in `retained` and `spare` `Volatile` on Apple Metal backends.
#[inline]
pub(crate) fn mark_pools_volatile(retained: &[Target], spare: &[Target]) {
    for t in retained.iter().chain(spare.iter()) {
        mark_target_volatile(t);
    }
}

impl Renderer {
    /// Marks currently parked `Layers::retained` and `Layers::spare` textures `Volatile` on
    /// Apple Metal backends so XNU can reclaim their backing pages under memory pressure.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn mark_idle_layer_pools_volatile(&self) {
        mark_pools_volatile(&self.layers.retained, &self.layers.spare);
        for rt in &self.layers.tiled.retained {
            mark_target_volatile(&rt.target);
        }
    }

    /// Re-promotes `Layers::retained` and `Layers::spare` via `promote`, evicting any target
    /// whose backing pages were reclaimed (`PurgeableState::Empty`) and removing evicted cache
    /// nodes from `resident`. Returns the number of purged targets discarded.
    pub fn promote_idle_layer_pools_with(
        &mut self,
        resident: &mut std::collections::HashMap<u64, u64>,
        mut promote: impl FnMut(&wgpu::Texture) -> Option<PurgeableState>,
    ) -> usize {
        let mut purged = promote_pool_with(
            &mut self.layers.retained,
            &mut self.layers.spare,
            resident,
            &mut promote,
        );
        self.layers.tiled.retained.retain(|rt| {
            if promote_target_with(&rt.target, &mut promote) == LayerPromote::Purged {
                resident.remove(&rt.key.node);
                purged += 1;
                false
            } else {
                true
            }
        });
        if purged > 0 {
            self.trim_layer_slabs();
            self.sync_layers_and_staging_gauges();
        }
        purged
    }

    /// Drops completed idle Metal `Store::spares` non-blockingly at rest or soft trim using a
    /// zero-timeout `PollType::Wait { submission_index: None, timeout: Some(Duration::ZERO) }`.
    #[inline]
    pub(super) fn trim_metal_spares_at_rest(&self) {
        #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
        if let Some(device) = self.live_device_for_trim() {
            let _ = rune_gpu::health::poll(
                &device,
                wgpu::PollType::Wait {
                    submission_index: None,
                    timeout: Some(std::time::Duration::ZERO),
                },
            );
        }
    }
}
