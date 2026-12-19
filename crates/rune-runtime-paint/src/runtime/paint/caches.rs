//! Typed `PaintEngineSlot` storage and extension-trait accessors for the seven lazy paint slots on
//! [`PaintState`] (`fast`, `pixel_snap`, `static_scales`, `keep`, `node_caches`, `text_quads` /
//! `isolated_text_quads`, and `gradient_glyphs`).
//!
//! Keeping these concrete wrappers, downcasts, and [`PaintState`] cache helpers here decouples
//! `paint::state` and `paint::state::*` from paint modules moving into `crates/rune-runtime-paint`
//! without adding `std::ops::Deref` impls on foreign slot types (avoiding `E0117` after extraction).

#![forbid(unsafe_code)]

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use std::any::Any;

use rune_motion::{NodeId, Scene};

use crate::runtime::HashMap;
use crate::runtime::types::TreeState;

use super::cache_layer::{NodeCache, ScaleSettle};
use super::content::GradientGlyphCache;
use super::content::shape_patch::PaintFastState;
use super::keep::{PaintKeep, rest_paint_state};
use super::pixel_snap::Glides;
use super::quads::TextQuads;
#[cfg(debug_assertions)]
use super::state::BitVec;
use super::state::{
    GradientGlyphsSlot, NodeCachesSlot, PaintEngineSlot, PaintFastSlot, PaintKeepSlot, PaintState,
    PixelSnapSlot,
    StaticScalesSlot, TextQuadsSlot, scratch,
};

/// Typed downcast accessors for a lazily initialized [`PaintEngineSlot`] wrapper.
///
/// Cold read, clear, and invalidation paths should call [`Self::get`] / [`Self::get_mut`] so
/// untouched slots stay unallocated.
#[doc(hidden)]
pub trait PaintSlotExt {
    /// Concrete cache value stored inside the slot.
    type Target;

    /// Returns the initialized cache without allocating, or `None` if untouched.
    fn get(&self) -> Option<&Self::Target>;

    /// Returns the initialized cache mutably without allocating, or `None` if untouched.
    fn get_mut(&mut self) -> Option<&mut Self::Target>;

    /// Returns the cache, initializing it once on first access if untouched.
    fn or_init(&self) -> &Self::Target;

    /// Returns the cache mutably, initializing it once on first access if untouched.
    fn or_insert(&mut self) -> &mut Self::Target;
}

macro_rules! impl_paint_slot {
    ($slot:ty, $box_ty:ident($target:ty), $init:expr) => {
        #[repr(transparent)]
        struct $box_ty($target);

        impl PaintEngineSlot for $box_ty {
            #[inline(always)]
            fn as_any(&self) -> &dyn Any {
                self
            }

            #[inline(always)]
            fn as_any_mut(&mut self) -> &mut dyn Any {
                self
            }
        }

        impl PaintSlotExt for $slot {
            type Target = $target;

            #[inline]
            fn get(&self) -> Option<&$target> {
                self.as_slot()
                    .and_then(|slot| slot.as_any().downcast_ref::<$box_ty>())
                    .map(|boxed| &boxed.0)
            }

            #[inline]
            fn get_mut(&mut self) -> Option<&mut $target> {
                self.as_slot_mut()
                    .and_then(|slot| slot.as_any_mut().downcast_mut::<$box_ty>())
                    .map(|boxed| &mut boxed.0)
            }

            #[inline]
            fn or_init(&self) -> &$target {
                #[cold]
                #[inline(never)]
                fn init() -> Box<dyn PaintEngineSlot> {
                    Box::new($box_ty($init))
                }
                &self
                    .get_or_init_slot(init)
                    .as_any()
                    .downcast_ref::<$box_ty>()
                    .expect(concat!(
                        "PaintState ",
                        stringify!($slot),
                        " slot must hold ",
                        stringify!($box_ty)
                    ))
                    .0
            }

            #[inline]
            fn or_insert(&mut self) -> &mut $target {
                #[cold]
                #[inline(never)]
                fn init() -> Box<dyn PaintEngineSlot> {
                    Box::new($box_ty($init))
                }
                &mut self
                    .get_or_init_slot_mut(init)
                    .as_any_mut()
                    .downcast_mut::<$box_ty>()
                    .expect(concat!(
                        "PaintState ",
                        stringify!($slot),
                        " slot must hold ",
                        stringify!($box_ty)
                    ))
                    .0
            }
        }
    };
}

impl_paint_slot!(PaintFastSlot, PaintFastBox(PaintFastState), PaintFastState::default());
impl_paint_slot!(PixelSnapSlot, PixelSnapBox(Glides), Glides::default());
impl_paint_slot!(
    StaticScalesSlot,
    StaticScalesBox(HashMap<NodeId, ScaleSettle>),
    HashMap::default()
);
impl_paint_slot!(PaintKeepSlot, PaintKeepBox(PaintKeep), PaintKeep::default());
impl_paint_slot!(
    NodeCachesSlot,
    NodeCachesBox(HashMap<NodeId, NodeCache>),
    HashMap::default()
);
impl_paint_slot!(TextQuadsSlot, TextQuadsBox(TextQuads), TextQuads::new());
impl_paint_slot!(
    GradientGlyphsSlot,
    GradientGlyphsBox(GradientGlyphCache),
    GradientGlyphCache::new()
);

impl PaintStateCachesExt for PaintState {
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn rest(
        &mut self,
        live_nodes: usize,
        live_inst: usize,
        live_hits: [usize; 5],
        live_marks: usize,
        live_sticky_frames: usize,
        idle_rest: bool,
        tree: &TreeState,
    ) {
        rest_paint_state(
            self,
            live_nodes,
            live_inst,
            live_hits,
            live_marks,
            live_sticky_frames,
            idle_rest,
            tree,
        );
        if self.present.as_mut().is_some_and(|p| p.rest(idle_rest)) {
            self.present = None;
        }
        if idle_rest {
            self.clear_isolated_caches();
            scratch::clear_range_pool();
        } else {
            if let Some(isolated) = self.isolated_text_quads.get_mut() {
                let seen = &self.seen;
                isolated.trim_unused(
                    |id| tree.node_index.contains_key(&id),
                    |id| {
                        tree.node_index
                            .get(&id)
                            .is_some_and(|&i| seen.get(i).copied().unwrap_or(false))
                    },
                );
            }
            if self.isolated_node_scratch.capacity() > 64 {
                self.isolated_node_scratch = Vec::new();
            }
            if self.isolated_inh_scratch.capacity() > 64 {
                self.isolated_inh_scratch = Vec::new();
            }
            if self.isolated_layers_scratch.capacity() > 16 {
                self.isolated_layers_scratch = Vec::new();
            }
        }
    }

    /// Releases persistent isolated-paint quad cache and pooled scratch buffers (on idle rest or
    /// hidden-window cleanup).
    #[inline]
    fn clear_isolated_caches(&mut self) {
        if let Some(isolated) = self.isolated_text_quads.get_mut() {
            isolated.clear();
        }
        self.isolated_node_scratch = Vec::new();
        self.isolated_inh_scratch = Vec::new();
        self.isolated_layers_scratch = Vec::new();
        self.isolated_instance_cap = 0;
        self.isolated_backdrop_blur = None;
    }

    /// Debug builds: total `PaintKeep` self-check mismatches observed (both unshifted and
    /// scroll-shifted copies). Always `0` in release builds.
    #[inline]
    fn keep_check_mismatches(&self) -> usize {
        #[cfg(debug_assertions)]
        {
            self.keep
                .get()
                .map_or(0, |keep| keep.check_mismatches + keep.verify_mismatches)
        }
        #[cfg(not(debug_assertions))]
        {
            0
        }
    }

    fn reset_keep_frame_counts(&mut self) {
        if let Some(keep) = self.keep.get_mut() {
            keep.frame_hits = 0;
            keep.frame_misses = 0;
        }
    }

    fn keep_frame_counts(&self) -> (u32, u32) {
        self.keep
            .get()
            .map_or((0, 0), |keep| (keep.frame_hits, keep.frame_misses))
    }

    #[cfg(any(test, feature = "test-helpers"))]
    fn keep_last_kept(&self) -> usize {
        self.keep.get().map_or(0, |keep| keep.last_kept)
    }

    /// Debug builds: copy kept subtrees instead of repainting them for the self-check. No-op in release.
    #[inline]
    #[cfg_attr(not(debug_assertions), allow(unused_variables))]
    fn set_paint_keep_copies(&mut self, copies: bool) {
        #[cfg(debug_assertions)]
        {
            if copies {
                self.keep.or_insert().force_copy = true;
            } else if let Some(keep) = self.keep.get_mut() {
                keep.force_copy = false;
            }
        }
    }

    /// Debug builds: opt into panicking on any `PaintKeep` self-check mismatch. No-op in release.
    #[inline]
    #[cfg_attr(not(debug_assertions), allow(unused_variables))]
    fn set_paint_keep_strict(&mut self, strict: bool) {
        #[cfg(debug_assertions)]
        {
            if strict {
                self.keep.or_insert().strict_check = true;
            } else if let Some(keep) = self.keep.get_mut() {
                keep.strict_check = false;
            }
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    fn keep_mut(&mut self) -> &mut PaintKeep {
        self.keep.or_insert()
    }

    #[inline]
    fn scale_settling(&self) -> bool {
        self.scale_frame.is_some() || self.pixel_snap.get().is_some_and(Glides::easing)
    }

    #[inline]
    fn prune_static_scales(&mut self, scene: &Scene) {
        if let Some(scales) = self.static_scales.get_mut()
            && !scales.is_empty()
        {
            scales.retain(|id, _| scene.contains(*id));
        }
    }

    #[inline]
    fn record_static_scale_target(&mut self, id: NodeId, target: f32) {
        self.static_scales
            .or_insert()
            .insert(id, ScaleSettle::Still(target));
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    fn tracks_static_scale(&self, id: NodeId) -> bool {
        self.static_scales
            .get()
            .is_some_and(|scales| scales.contains_key(&id))
    }

    #[inline]
    fn prune_caches(
        &mut self,
        has_cache: bool,
        scene: &Scene,
        resident_caches: &mut HashMap<u64, u64>,
    ) {
        if !has_cache {
            if let Some(caches) = self.node_caches.get_mut()
                && !caches.is_empty()
            {
                caches.clear();
            }
            if !resident_caches.is_empty() {
                resident_caches.clear();
            }
        } else {
            if let Some(caches) = self.node_caches.get_mut()
                && !caches.is_empty()
            {
                caches.retain(|id, _| scene.contains(*id));
            }
            if !resident_caches.is_empty() {
                resident_caches.retain(|id, _| scene.contains(NodeId(*id)));
            }
        }
    }

    #[inline]
    fn begin_frame(&mut self) {
        self.keep.or_insert().frame += 1;
        self.drawn_rect_wrote = false;
    }

    #[inline]
    fn record_moved(&mut self, ids: impl IntoIterator<Item = NodeId>) {
        if let Some(keep) = self.keep.get_mut() {
            keep.moved.extend(ids);
        }
    }

    #[inline]
    fn note_cycle_other_deadline(&mut self) {
        if let Some(keep) = self.keep.get_mut() {
            keep.cycles.other_deadline();
        }
    }

    #[inline]
    fn take_cycle_check_clock(&mut self) -> Option<f64> {
        self.keep
            .get_mut()
            .and_then(|keep| keep.cycles.check_clock.take())
    }

    fn take_cycle_check_t(&mut self) -> Option<f64> {
        self.keep
            .get_mut()
            .and_then(|keep| keep.cycles.check_t.take())
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    fn text_quad_count(&self) -> usize {
        self.text_quads.get().map_or(0, TextQuads::len)
    }

    /// Copies `keep.drawn_scale[o..o + len]` into `self.drawn_scale[i..i + len]` while keeping
    /// `self.drawn_scale` empty whenever all copied and current scales are `1.0`.
    #[inline]
    fn copy_kept_drawn_scale(&mut self, i: usize, o: usize, len: usize) {
        if len == 0 {
            return;
        }
        self.spatial.copy_kept_node_sids(i, o, len);
        let prev = self
            .keep
            .get()
            .map_or(&[][..], |keep| keep.drawn_scale.as_slice());
        if prev.is_empty() {
            if !self.drawn_scale.is_empty() {
                self.drawn_scale[i..i + len].fill(1.0);
            }
            return;
        }
        let src = &prev[o..o + len];
        if self.drawn_scale.is_empty() {
            if !src.iter().any(|&v| v.to_bits() != 1.0_f32.to_bits()) {
                return;
            }
            self.drawn_scale.resize(self.drawn.len(), 1.0);
        }
        self.drawn_scale[i..i + len].copy_from_slice(src);
    }

    /// Copies `keep.seen[o..o + len]` into `self.seen[i..i + len]`.
    #[inline]
    fn copy_kept_seen(&mut self, i: usize, o: usize, len: usize) {
        if let Some(keep) = self.keep.get_mut() {
            self.seen.copy_range_from(i, &keep.seen, o, len);
            keep.copy_scene_stamps(i, o, len);
        }
    }

    /// Debug self-check: compares `self.drawn_scale[r..r + len]` with `keep.drawn_scale[o..o + len]`,
    /// treating empty lazy buffers as all `1.0`.
    #[cfg(debug_assertions)]
    #[inline]
    fn kept_drawn_scale_eq(&self, r: usize, o: usize, len: usize) -> bool {
        let cur = &self.drawn_scale;
        let prev = self
            .keep
            .get()
            .map_or(&[][..], |keep| keep.drawn_scale.as_slice());
        match (cur.is_empty(), prev.is_empty()) {
            (true, true) => true,
            (true, false) => prev[o..o + len].iter().all(|&v| v == 1.0),
            (false, true) => cur[r..r + len].iter().all(|&v| v == 1.0),
            (false, false) => cur[r..r + len] == prev[o..o + len],
        }
    }

    /// Debug self-check: compares `self.seen[r..r + len]` with `keep.seen[o..o + len]`.
    #[cfg(debug_assertions)]
    #[inline]
    fn kept_seen_eq(&self, r: usize, o: usize, len: usize) -> bool {
        let empty = BitVec::new();
        self.seen
            .range_eq(r, self.keep.get().map_or(&empty, |keep| &keep.seen), o, len)
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintStateCachesExt {
    fn rest(&mut self, live_nodes: usize, live_inst: usize, live_hits: [usize; 5], live_marks: usize, live_sticky_frames: usize, idle_rest: bool, tree: &TreeState);
    fn clear_isolated_caches(&mut self);
    fn keep_check_mismatches(&self) -> usize;
    fn reset_keep_frame_counts(&mut self);
    fn keep_frame_counts(&self) -> (u32, u32);
    #[cfg(any(test, feature = "test-helpers"))]
    fn keep_last_kept(&self) -> usize;
    fn set_paint_keep_copies(&mut self, copies: bool);
    fn set_paint_keep_strict(&mut self, strict: bool);
    #[cfg(any(test, feature = "test-helpers"))]
    fn keep_mut(&mut self) -> &mut PaintKeep;
    fn scale_settling(&self) -> bool;
    fn prune_static_scales(&mut self, scene: &Scene);
    fn record_static_scale_target(&mut self, id: NodeId, target: f32);
    #[cfg(any(test, feature = "test-helpers"))]
    fn tracks_static_scale(&self, id: NodeId) -> bool;
    fn prune_caches(&mut self, has_cache: bool, scene: &Scene, resident_caches: &mut HashMap<u64, u64>);
    fn begin_frame(&mut self);
    fn record_moved(&mut self, ids: impl IntoIterator<Item = NodeId>);
    fn note_cycle_other_deadline(&mut self);
    fn take_cycle_check_clock(&mut self) -> Option<f64>;
    fn take_cycle_check_t(&mut self) -> Option<f64>;
    #[cfg(any(test, feature = "test-helpers"))]
    fn text_quad_count(&self) -> usize;
    fn copy_kept_drawn_scale(&mut self, i: usize, o: usize, len: usize);
    fn copy_kept_seen(&mut self, i: usize, o: usize, len: usize);
    #[cfg(debug_assertions)]
    fn kept_drawn_scale_eq(&self, r: usize, o: usize, len: usize) -> bool;
    #[cfg(debug_assertions)]
    fn kept_seen_eq(&self, r: usize, o: usize, len: usize) -> bool;
}
