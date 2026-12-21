//! Internal retained layer representation, snapshot track carryover, and per-layer old+new ink
//! damage classification.

use std::sync::Arc;

use rune_motion::Vec2;

use super::frame::{DamageReason, DamageRect};
use super::geom::PresentRect;
use super::motion::{OpacityTrack, ScrollTrack, Vec2Track};
use super::patch::ScrollReport;
use super::registry::dedup_fences;
use super::types::{
    CompositingMode, HitRegion, LayerTraits, ResourceFence, RetainedLayerDesc, RetainedLayerId,
    ScrollConfig, TargetGeneration,
};

#[inline]
fn approx_vec2(a: Vec2, b: Vec2, eps: f32) -> bool {
    (a.x - b.x).abs() <= eps && (a.y - b.y).abs() <= eps
}

/// Internal presenter-owned state for one committed retained 2D layer.
#[derive(Clone, Debug)]
pub(crate) struct RetainedLayer {
    pub(crate) id: RetainedLayerId,
    pub(crate) content_id: Option<u64>,
    pub(crate) generation: TargetGeneration,
    pub(crate) content_rev: u64,
    pub(crate) local_bounds: PresentRect,
    pub(crate) clip_rect: PresentRect,
    pub(crate) translation: Vec2Track,
    pub(crate) opacity: OpacityTrack,
    pub(crate) force_isolated: bool,
    pub(crate) pinned_for_composition: bool,
    pub(crate) pinned_translation: Vec2,
    pub(crate) pinned_scroll: Vec2,
    pub(crate) scroll: Option<ScrollTrack>,
    pub(crate) hit_regions: Arc<[HitRegion]>,
    pub(crate) resource_fences: Arc<[ResourceFence]>,
    pub(crate) prev_visual: Option<PrevLayerVisual>,
}

impl RetainedLayer {
    pub(crate) fn from_desc(
        desc: RetainedLayerDesc,
        content_rev: u64,
        alloc_epoch: &mut impl FnMut() -> u64,
    ) -> Self {
        let viewport = desc.local_bounds.size();
        let scroll = desc
            .scroll
            .map(|cfg| ScrollTrack::new(cfg, viewport, alloc_epoch()));
        let pinned_scroll = scroll.map_or(Vec2::ZERO, |s| s.offset());
        Self {
            id: desc.id,
            content_id: desc.content_id,
            generation: desc.generation,
            content_rev,
            local_bounds: desc.local_bounds,
            clip_rect: desc.clip_rect,
            translation: Vec2Track::at_rest(desc.translation),
            opacity: OpacityTrack::at_rest(desc.opacity),
            force_isolated: desc.force_isolated,
            pinned_for_composition: desc.pinned_for_composition,
            pinned_translation: desc.translation,
            pinned_scroll,
            scroll,
            hit_regions: desc.hit_regions,
            resource_fences: dedup_fences(desc.resource_fences),
            prev_visual: None,
        }
    }

    /// Updates base layout bounds and clip rect in place, preserving live spring/opacity tracks
    /// and re-clamping any active scroll track to the new viewport size without resetting offset.
    pub(crate) fn update_bounds(
        &mut self,
        local_bounds: PresentRect,
        clip_rect: PresentRect,
    ) -> (Option<ScrollReport>, bool) {
        self.local_bounds = local_bounds;
        self.clip_rect = clip_rect;
        if let Some(scroll) = &mut self.scroll {
            let pop = scroll.populated();
            let (moved, edges) = scroll.set_populated(pop, local_bounds.size());
            let clamped = edges.is_any();
            let report = (moved || clamped).then(|| scroll.make_report(self.id, Vec2::ZERO));
            (report, clamped)
        } else {
            (None, false)
        }
    }

    /// Builds a layer for snapshot recovery, carrying over active spring/opacity/scroll tracks
    /// whenever `old` matches `(id, generation)` so recovery neither freezes mid-flight motion nor
    /// breaks in-flight scroll reconciliation.
    pub(crate) fn from_snapshot_carrying_over(
        desc: RetainedLayerDesc,
        old: Option<&RetainedLayer>,
        now_s: f64,
        content_rev: u64,
        alloc_epoch: &mut impl FnMut() -> u64,
    ) -> (Self, Option<ScrollReport>, bool) {
        let Some(prev) = old.filter(|p| p.generation == desc.generation) else {
            let mut layer = Self::from_desc(desc, content_rev, alloc_epoch);
            let report = layer
                .scroll
                .as_mut()
                .map(|s| s.make_report(layer.id, Vec2::ZERO));
            return (layer, report, false);
        };

        let viewport = desc.local_bounds.size();
        let translation = if prev.translation.is_moving(now_s)
            && (approx_vec2(prev.translation.target(), desc.translation, 0.05)
                || approx_vec2(prev.translation.sample(now_s).0, desc.translation, 0.05))
        {
            prev.translation
        } else {
            Vec2Track::at_rest(desc.translation)
        };

        let opacity = if prev.opacity.is_moving(now_s)
            && ((prev.opacity.target() - desc.opacity).abs() <= 0.001
                || (prev.opacity.peek(now_s) - desc.opacity).abs() <= 0.001)
        {
            prev.opacity
        } else {
            OpacityTrack::at_rest(desc.opacity)
        };

        let mut report = None;
        let mut clamped = false;
        let scroll = match (prev.scroll, desc.scroll) {
            (Some(mut prev_scroll), Some(cfg)) if !cfg.reset_on_snapshot => {
                prev_scroll.set_decay(cfg.decay);
                let (moved, edges) = prev_scroll.set_populated(cfg.populated, viewport);
                if edges.is_any() {
                    clamped = true;
                }
                if moved || edges.is_any() {
                    report = Some(prev_scroll.make_report(desc.id, Vec2::ZERO));
                }
                Some(prev_scroll)
            }
            (_, Some(cfg)) => {
                let mut fresh = ScrollTrack::new(cfg, viewport, alloc_epoch());
                report = Some(fresh.make_report(desc.id, Vec2::ZERO));
                Some(fresh)
            }
            (_, None) => None,
        };

        let pinned_translation = if desc.pinned_for_composition && prev.pinned_for_composition {
            prev.pinned_translation
        } else {
            translation.sample(now_s).0
        };
        let pinned_scroll = if desc.pinned_for_composition && prev.pinned_for_composition {
            prev.pinned_scroll
        } else {
            scroll
                .as_ref()
                .map_or(Vec2::ZERO, |s| s.peek_offset(now_s, viewport))
        };

        let layer = Self {
            id: desc.id,
            content_id: desc.content_id,
            generation: desc.generation,
            content_rev,
            local_bounds: desc.local_bounds,
            clip_rect: desc.clip_rect,
            translation,
            opacity,
            force_isolated: desc.force_isolated,
            pinned_for_composition: desc.pinned_for_composition,
            pinned_translation,
            pinned_scroll,
            scroll,
            hit_regions: desc.hit_regions,
            resource_fences: dedup_fences(desc.resource_fences),
            prev_visual: None,
        };
        (layer, report, clamped)
    }

    pub(crate) fn is_moving(&self, now_s: f64) -> bool {
        if self.opacity.is_moving(now_s) {
            return true;
        }
        if self.pinned_for_composition {
            return false;
        }
        self.translation.is_moving(now_s)
            || self.scroll.as_ref().is_some_and(|s| s.is_moving(now_s))
    }

    pub(crate) fn to_desc_at(&self, now_s: f64) -> RetainedLayerDesc {
        let (translation, _, _) = if self.pinned_for_composition {
            (self.pinned_translation, Vec2::ZERO, false)
        } else {
            self.translation.sample(now_s)
        };
        let scroll = self.scroll.as_ref().map(|s| ScrollConfig {
            populated: s.populated(),
            initial_offset: if self.pinned_for_composition {
                self.pinned_scroll
            } else {
                s.peek_offset(now_s, self.local_bounds.size())
            },
            decay: s.decay(),
            reset_on_snapshot: false,
        });
        RetainedLayerDesc {
            id: self.id,
            content_id: self.content_id,
            generation: self.generation,
            local_bounds: self.local_bounds,
            clip_rect: self.clip_rect,
            translation,
            opacity: self.opacity.peek(now_s),
            force_isolated: self.force_isolated,
            pinned_for_composition: self.pinned_for_composition,
            scroll,
            hit_regions: Arc::clone(&self.hit_regions),
            resource_fences: Arc::clone(&self.resource_fences),
            traits: LayerTraits::SUPPORTED_2D,
        }
    }

    pub(crate) fn approx_heap_bytes(&self) -> usize {
        self.hit_regions.len() * core::mem::size_of::<HitRegion>()
            + self.resource_fences.len() * core::mem::size_of::<ResourceFence>()
    }
}

/// Previous-frame visual fingerprint used for exact old+new incremental damage rects.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PrevLayerVisual {
    pub(crate) order: u32,
    pub(crate) generation: TargetGeneration,
    pub(crate) content_rev: u64,
    pub(crate) screen_bounds: PresentRect,
    pub(crate) visible_bounds: Option<PresentRect>,
    pub(crate) scroll_offset: Vec2,
    pub(crate) opacity: f32,
    pub(crate) compositing: CompositingMode,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<PrevLayerVisual>() <= 72);

/// Emits incremental dirty rectangles (uncovered previous ink + new ink) for one layer.
pub(crate) fn push_layer_damage(
    prev: Option<&PrevLayerVisual>,
    visual: &PrevLayerVisual,
    viewport: PresentRect,
    damage: &mut Vec<DamageRect>,
) {
    let new_vis = if visual.opacity > 0.0 {
        visual.visible_bounds.and_then(|r| r.intersect(viewport))
    } else {
        None
    };
    let Some(prev) = prev else {
        if let Some(rect) = new_vis {
            damage.push(DamageRect {
                rect,
                reason: DamageReason::LayerInserted,
            });
        }
        return;
    };
    let reason = if prev.screen_bounds != visual.screen_bounds
        || prev.visible_bounds != visual.visible_bounds
    {
        Some(DamageReason::LayerMoved)
    } else if prev.scroll_offset != visual.scroll_offset {
        Some(DamageReason::LayerScrolled)
    } else if (prev.opacity - visual.opacity).abs() > 1e-5 || prev.compositing != visual.compositing
    {
        Some(DamageReason::LayerOpacityChanged)
    } else if prev.content_rev != visual.content_rev || prev.generation != visual.generation {
        Some(DamageReason::LayerContentChanged)
    } else if prev.order != visual.order {
        Some(DamageReason::LayerReordered)
    } else {
        None
    };
    if let Some(reason) = reason {
        let old_vis = if prev.opacity > 0.0 {
            prev.visible_bounds.and_then(|r| r.intersect(viewport))
        } else {
            None
        };
        if let Some(rect) = old_vis {
            damage.push(DamageRect { rect, reason });
        }
        if let Some(rect) = new_vis
            && old_vis != Some(rect)
        {
            damage.push(DamageRect { rect, reason });
        }
    }
}
/// Builds the front-to-back hit-order table strictly aligned with each layer's visible bounds,
/// pre-sizing the output with `hit_cap` entries accumulated during sampling.
pub(crate) fn build_hit_order(
    layers: &[RetainedLayer],
    samples: &[super::frame::LayerSample],
    viewport: PresentRect,
    hit_cap: usize,
) -> Vec<super::frame::HitEntry> {
    let mut hit_order = Vec::with_capacity(hit_cap);
    for (idx, layer) in layers.iter().enumerate().rev() {
        let sample = &samples[idx];
        let Some(clip) = sample.visible_bounds.and_then(|c| c.intersect(viewport)) else {
            continue;
        };
        let stationary_origin = sample.screen_bounds.origin();
        let content_origin = Vec2::new(
            stationary_origin.x - sample.snapped_scroll_offset.x,
            stationary_origin.y - sample.snapped_scroll_offset.y,
        );
        for (local_idx, region) in layer.hit_regions.iter().enumerate().rev() {
            if !region.pointer_events || (sample.opacity <= 0.0 && !region.hit_test_invisible) {
                continue;
            }
            let origin = if region.stationary {
                stationary_origin
            } else {
                content_origin
            };
            let screen_rect = PresentRect::new(
                origin.x + region.local_rect.x,
                origin.y + region.local_rect.y,
                region.local_rect.w,
                region.local_rect.h,
            );
            let Some(clipped_rect) = screen_rect.intersect(clip) else {
                continue;
            };
            hit_order.push(super::frame::HitEntry {
                target: region.target,
                layer: layer.id,
                clipped_rect,
                local_origin: screen_rect.origin(),
                target_generation: region.generation,
                layer_generation: layer.generation,
                local_idx: local_idx as u32,
                hit_test_invisible: region.hit_test_invisible,
                stationary: region.stationary,
            });
        }
    }
    hit_order
}

/// Computes approximate Rust heap bytes owned by a `CommittedScene`.
pub(crate) fn scene_heap_bytes(
    layers: &Vec<RetainedLayer>,
    index_cap: usize,
    removed_visuals_cap: usize,
    targets_bytes: usize,
) -> usize {
    let layers_bytes: usize = layers.iter().map(RetainedLayer::approx_heap_bytes).sum();
    layers.capacity() * core::mem::size_of::<RetainedLayer>()
        + layers_bytes
        + index_cap * (core::mem::size_of::<RetainedLayerId>() + core::mem::size_of::<usize>())
        + removed_visuals_cap * core::mem::size_of::<(RetainedLayerId, PrevLayerVisual)>()
        + targets_bytes
}

static SCENE_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.present.scene");

pub(crate) struct SceneGauge(procwatch::Lease);

impl Default for SceneGauge {
    fn default() -> Self {
        Self(procwatch::Lease::empty(&SCENE_GAUGE))
    }
}

impl core::fmt::Debug for SceneGauge {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("SceneGauge").field(&self.0.bytes()).finish()
    }
}

impl SceneGauge {
    #[inline]
    pub(crate) fn set(&mut self, bytes: usize) {
        if procwatch::gauges_enabled() {
            self.0.set(bytes);
        }
    }
}
