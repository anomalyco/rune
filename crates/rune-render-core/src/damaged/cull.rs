//! Instance and layer culling and bounds helpers for retained partial-damage frames.

use super::{Instance, Kind, MAX_RECTS};
use crate::SpatialNode;
use crate::upload::prefix::{UploadCleanSpan, UploadCleanSpans};

mod bounds;
mod hash;
mod loop_units;
mod rects;
mod runs;
mod spatial;
#[cfg(not(target_arch = "wasm32"))]
mod present;

use hash::{hash_block_geom, hash_block_layers, hash_spatial_nodes};
use loop_units::layer_scope_bounds_with_spatial;

pub use bounds::{Units, cycle_cull, effect_pixel_bounds, patched_bounds, unit_bounds, units, units_into};
#[cfg(not(target_arch = "wasm32"))]
pub(super) use loop_units::is_layer_marker;
pub use loop_units::{LoopUnitsState, loop_instance_geom_changed, patch_loop_units};
#[cfg(not(target_arch = "wasm32"))]
pub use present::{PresentBaseline, backdrop_effects_fit_present};
pub use rects::{
    gather_bounds, merge_min_waste, push_near_rect, rect_area, rect_contains, rect_empty, rect_to_u32, rect_union,
    u32_rect_to_i32,
};
pub use runs::{cull_runs, cull_runs_into, rect_reaches};
pub(crate) use spatial::SpatialCullMode;

/// Per-rectangle instance draw runs for a partial frame.
pub type Runs = Vec<Vec<std::ops::Range<u32>>>;

/// A partial frame's rectangles, the runs drawn in each, and whether a layer is among them.
pub type Cull = (Vec<[u32; 4]>, std::sync::Arc<Runs>, bool);

/// Instances hashed together as one cached-units block (`64 * 128 B = 8 KiB`).
const UNIT_BLOCK: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnitBlock { digest: [u64; 2], layer_digest: u64 }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnitsCacheKey {
    size: (u32, u32),
    len: usize,
    has_layers: bool,
    stream_gen: Option<u64>,
    spatial_digest: Option<[u64; 2]>,
    clip_ancestors: bool,
}

/// One-shot verified unchanged-range hint passed from `Renderer::damage_skip_ranges` (or
/// `Renderer::damage_skip_prefix`) to the upcoming `CullScratch::cull_instances` call on the same
/// frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingCullPrefix {
    base_stream_gen: u64,
    next_stream_gen: u64,
    instances_id: (usize, usize),
    clean_spans: UploadCleanSpans,
}

/// Reusable per-renderer culling scratch shared across `arm_damage_culled` and `arm_loop`.
/// Retains computed [`Units`] keyed by `(size, instances.len())` with a per-[`UNIT_BLOCK`]
/// geometry digest and layer-marker digest so unchanged/colour-only blocks skip `pixel_bounds`
/// and dirty blocks whose layer markers are unchanged patch in place.
#[derive(Default)]
pub struct CullScratch {
    pub units: Units,
    pub unit_blocks: Vec<UnitBlock>,
    pub units_key: Option<UnitsCacheKey>,
    pending_prefix: Option<PendingCullPrefix>,
    pub runs: Option<std::sync::Arc<Runs>>,
    pub spare: Runs,
    #[cfg(any(test, feature = "test-hooks"))] pub full_rebuilds: u64,
    #[cfg(any(test, feature = "test-hooks"))] pub patched_blocks: u64,
    #[cfg(any(test, feature = "test-hooks"))] pub skipped_blocks: u64,
}

impl CullScratch {
    pub const UNITS_TRIM_CAP: usize = 16_384;

    pub fn clear_units_cache(&mut self) {
        self.units.clear(); self.units.shrink_to_fit();
        self.unit_blocks.clear(); self.unit_blocks.shrink_to_fit();
        self.units_key = None;
        self.pending_prefix = None;
    }

    pub fn clear_and_shrink(&mut self) {
        self.clear_units_cache();
        self.runs = None;
        self.spare.clear(); self.spare.shrink_to_fit();
    }

    /// Records a one-shot verified unchanged leading instance prefix (`verified_prefix`) validated
    /// against `Baseline::Shadow` generation `base_stream_gen` for the upcoming `instances_id`
    /// (`(ptr, len)`) assigned generation `next_stream_gen`.
    #[inline]
    pub(crate) fn set_pending_verified_prefix(
        &mut self,
        base_stream_gen: u64,
        next_stream_gen: u64,
        instances_id: (usize, usize),
        verified_prefix: usize,
    ) {
        let clean_spans = UploadCleanSpans::from_edges_and_spans(
            verified_prefix,
            &[],
            0,
            verified_prefix,
            false,
        );
        self.set_pending_verified_ranges(base_stream_gen, next_stream_gen, instances_id, clean_spans);
    }

    /// Records a one-shot verified set of normalized unchanged instance spans (`clean_spans`)
    /// validated against `Baseline::Shadow` generation `base_stream_gen` for the upcoming
    /// `instances_id` (`(ptr, len)`) assigned generation `next_stream_gen`.
    #[inline]
    pub(crate) fn set_pending_verified_ranges(
        &mut self,
        base_stream_gen: u64,
        next_stream_gen: u64,
        instances_id: (usize, usize),
        clean_spans: UploadCleanSpans,
    ) {
        self.pending_prefix = (next_stream_gen != 0).then_some(PendingCullPrefix {
            base_stream_gen,
            next_stream_gen,
            instances_id,
            clean_spans,
        });
    }

    /// Clears any unconsumed verified-prefix hint at frame end (`finalize_shadow_prefix_stamp`).
    #[inline]
    pub(crate) fn clear_pending_verified_prefix(&mut self) {
        self.pending_prefix = None;
    }

    pub fn stash_runs(&mut self, runs: Option<std::sync::Arc<Runs>>) {
        if let Some(mut arc) = runs && std::sync::Arc::get_mut(&mut arc).is_some() { self.runs = Some(arc); }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn cull_into(
        &mut self, fallback: &mut Option<std::sync::Arc<Runs>>, instances: &[Instance],
        units: &[(std::ops::Range<u32>, [i32; 4])], rects: &[[i32; 4]], always: &[u32],
    ) -> (std::sync::Arc<Runs>, bool) {
        cull_into_slots(&mut self.runs, &mut self.spare, fallback, instances, units, rects, always, true)
    }

    #[cfg(target_arch = "wasm32")]
    pub fn cull_instances_always(
        &mut self,
        fallback: &mut Option<std::sync::Arc<Runs>>,
        instances: &[Instance],
        size: (u32, u32),
        rects: &[[i32; 4]],
        always: &[u32],
    ) -> Result<(std::sync::Arc<Runs>, bool), &'static str> {
        self.sync_units(instances, size, &[], true)?;
        Ok(cull_into_slots(&mut self.runs, &mut self.spare, fallback, instances, &self.units, rects, always, true))
    }

    fn patch_cached_units(
        &mut self,
        instances: &[Instance],
        size: (u32, u32),
        has_layers: bool,
        clean_spans: &[UploadCleanSpan],
        spatial_nodes: &[SpatialNode],
        clip_ancestors: bool,
    ) -> bool {
        let Some((dirty, skipped)) = runs::patch_cached_unit_blocks(
            &mut self.units,
            &mut self.unit_blocks,
            instances,
            size,
            has_layers,
            clean_spans,
            spatial_nodes,
            clip_ancestors,
        ) else {
            return false;
        };
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.patched_blocks += dirty as u64;
            self.skipped_blocks += skipped as u64;
        }
        #[cfg(not(any(test, feature = "test-hooks")))]
        let _ = (dirty, skipped);
        true
    }

    fn sync_units(
        &mut self,
        instances: &[Instance],
        size: (u32, u32),
        spatial_nodes: &[SpatialNode],
        clip_ancestors: bool,
    ) -> Result<(), &'static str> {
        let spatial_digest = hash_spatial_nodes(spatial_nodes);
        let clip_ancestors = spatial_digest.is_none() || clip_ancestors;
        let id = (instances.as_ptr().addr(), instances.len());
        let pending = self.pending_prefix.take().filter(|p| p.instances_id == id);
        let next_stream_gen = pending.map(|p| p.next_stream_gen);
        if let Some(key) = self.units_key
            && key.size == size
            && key.spatial_digest == spatial_digest
            && key.clip_ancestors == clip_ancestors
        {
            let matched = match (key.stream_gen, pending) {
                (Some(cached_gen), Some(p))
                    if cached_gen != 0 && p.base_stream_gen == cached_gen =>
                {
                    Some(p.clean_spans)
                }
                _ => None,
            };
            if key.len == instances.len() {
                let clean = matched.as_ref().map_or(&[][..], UploadCleanSpans::as_slice);
                if self.patch_cached_units(instances, size, key.has_layers, clean, spatial_nodes, clip_ancestors) {
                    self.units_key = Some(UnitsCacheKey {
                        stream_gen: next_stream_gen,
                        ..key
                    });
                    return Ok(());
                }
            }
            let skip_blocks = matched
                .as_ref()
                .and_then(|s| s.as_slice().first())
                .filter(|s| s.start == 0)
                .map_or(0, |s| {
                    (s.end as usize / UNIT_BLOCK)
                        .min(key.len / UNIT_BLOCK)
                        .min(instances.len() / UNIT_BLOCK)
                });
            if skip_blocks > 0 {
                match runs::rebuild_units_from_prefix(
                    &mut self.units,
                    &mut self.unit_blocks,
                    instances,
                    size,
                    key.has_layers,
                    skip_blocks,
                    spatial_nodes,
                    clip_ancestors,
                ) {
                    Ok(Some((kept_blocks, has_layers))) => {
                        self.units_key = Some(UnitsCacheKey {
                            size,
                            len: instances.len(),
                            has_layers,
                            stream_gen: next_stream_gen,
                            spatial_digest,
                            clip_ancestors,
                        });
                        #[cfg(any(test, feature = "test-hooks"))]
                        {
                            self.skipped_blocks += kept_blocks as u64;
                        }
                        #[cfg(not(any(test, feature = "test-hooks")))]
                        let _ = kept_blocks;
                        return Ok(());
                    }
                    Ok(None) => {}
                    Err(e) => {
                        self.units_key = None;
                        return Err(e);
                    }
                }
            }
        }
        self.units_key = None;
        if let Err(e) = bounds::units_into_with_spatial(instances, size, spatial_nodes, clip_ancestors, &mut self.units) {
            self.unit_blocks.clear();
            return Err(e);
        }
        let mut has_layers = false;
        self.unit_blocks.clear();
        self.unit_blocks.extend(instances.chunks(UNIT_BLOCK).map(|block| {
            let layer_digest = hash_block_layers(block);
            let has_layer = layer_digest != 0;
            has_layers |= has_layer;
            UnitBlock { digest: hash_block_geom(block, has_layer), layer_digest }
        }));
        self.units_key = Some(UnitsCacheKey {
            size,
            len: instances.len(),
            has_layers,
            stream_gen: next_stream_gen,
            spatial_digest,
            clip_ancestors,
        });
        #[cfg(any(test, feature = "test-hooks"))] { self.full_rebuilds += 1; }
        Ok(())
    }

    pub(crate) fn cull_instances_spatial(
        &mut self,
        fallback: &mut Option<std::sync::Arc<Runs>>,
        instances: &[Instance],
        size: (u32, u32),
        rects: &[[i32; 4]],
        spatial_nodes: &[SpatialNode],
        mode: SpatialCullMode,
    ) -> Option<(std::sync::Arc<Runs>, bool)> {
        let apply_inline_clips = !(spatial::has_active_spatial(spatial_nodes) && mode.flatten_layers);
        let out = self.sync_units(instances, size, spatial_nodes, mode.clip_ancestors).ok().map(|()| {
            cull_into_slots(
                &mut self.runs,
                &mut self.spare,
                fallback,
                instances,
                &self.units,
                rects,
                &[],
                apply_inline_clips,
            )
        });
        if self.units.capacity() > Self::UNITS_TRIM_CAP && self.units.capacity() > instances.len().saturating_mul(4) {
            self.units.shrink_to(instances.len().saturating_mul(2).max(1024));
            self.unit_blocks.shrink_to(instances.len().div_ceil(UNIT_BLOCK).saturating_mul(2).max(16));
        }
        out
    }

    pub fn cull_instances(
        &mut self, fallback: &mut Option<std::sync::Arc<Runs>>, instances: &[Instance], size: (u32, u32), rects: &[[i32; 4]],
    ) -> Option<(std::sync::Arc<Runs>, bool)> {
        self.cull_instances_spatial(fallback, instances, size, rects, &[], SpatialCullMode::UBER)
    }
}

fn cull_into_slots(
    runs_slot: &mut Option<std::sync::Arc<Runs>>, spare: &mut Runs, fallback: &mut Option<std::sync::Arc<Runs>>,
    instances: &[Instance], units: &[(std::ops::Range<u32>, [i32; 4])], rects: &[[i32; 4]], always: &[u32],
    apply_inline_clips: bool,
) -> (std::sync::Arc<Runs>, bool) {
    let mut arc = [runs_slot, fallback]
        .into_iter()
        .find_map(|slot| { let mut a = slot.take()?; std::sync::Arc::get_mut(&mut a).is_some().then_some(a) })
        .unwrap_or_else(|| std::sync::Arc::new(Vec::new()));
    let layers = if let Some(runs) = std::sync::Arc::get_mut(&mut arc) {
        runs::cull_runs_into_with_clips(instances, units, rects, always, apply_inline_clips, runs, spare)
    } else {
        let mut runs = Vec::with_capacity(rects.len());
        let layers = runs::cull_runs_into_with_clips(instances, units, rects, always, apply_inline_clips, &mut runs, spare);
        arc = std::sync::Arc::new(runs);
        layers
    };
    (arc, layers)
}

#[cfg(test)]
#[path = "cull_tests.rs"]
mod cull_tests;
