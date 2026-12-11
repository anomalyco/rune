//! Per-frame layer decisions and target pool assignments.

use super::{
    BUCKET, Describe, Disposition, Kept, Layer, Move, Planned, Planner, Pools, Source, bucket_of,
    is_scissor_clip, rect_of,
};
use crate::Blend;
#[cfg(any(test, feature = "test-hooks"))]
use crate::layers::MAX_RETAINED_TARGETS;
use crate::layers::{MAX_SPARE_TARGETS, spare_bytes_for_bpp};

/// Whether a target of `size` fits a layer drawing `width`×`height` (bucket `bucket`), used alike
/// when keeping a slot's target, handing one to a later layer, and claiming a parked spare.
/// Exact-bucket targets always fit even when bucket rounding alone exceeds twice the layer's area,
/// and the 2x area cap floors each axis to one bucket so tiny or thin layers keep a spare they
/// claimed and do not thrash on every step.
fn size_fits(size: [u32; 2], width: u32, height: u32, bucket: [u32; 2]) -> bool {
    size[0] >= width
        && size[1] >= height
        && (size == bucket
            || u64::from(size[0]) * u64::from(size[1])
                <= 2 * u64::from(width.max(BUCKET)) * u64::from(height.max(BUCKET)))
}

impl Planner {
    /// Decides what every layer of `plan` does this frame, and every change to the target pools it
    /// takes. It reads each target where `pools` holds it: a layer whose slot fits reads no spare,
    /// and when a slot does not fit it checks later layers' slots (`later_taker`) before parking
    /// it in the bounded spare pool (or dropping if oversized) and reading a spare. It moves
    /// nothing and needs no device, so a walk of
    /// frames drives it. A cache's target is at most `max_dim` a side; any target at most
    /// `max_target`, the device's limit, past which a layer draws straight into its parent.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn decide<T: Describe>(
        &mut self,
        plan: &[Layer],
        pools: &Pools<'_, T>,
        budget: u64,
        isolate: bool,
        max_dim: u32,
        max_target: u32,
    ) {
        self.decide_with_target_cap(
            plan,
            pools,
            budget,
            MAX_RETAINED_TARGETS,
            isolate,
            max_dim,
            max_target,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn decide_with_target_cap<T: Describe>(
        &mut self,
        plan: &[Layer],
        pools: &Pools<'_, T>,
        budget: u64,
        max_caches: usize,
        isolate: bool,
        max_dim: u32,
        max_target: u32,
    ) {
        let bpp = pools.bpp;
        self.dispositions.clear();
        self.dispositions.resize(plan.len(), Disposition::Skip);
        self.slots.clear();
        self.slots.extend(
            pools
                .slots
                .iter()
                .enumerate()
                .map(|(index, t)| t.is_some().then_some(Source::Slot(index))),
        );
        self.moves.clear();
        self.kept.reset(pools.retained.len());
        self.parked.reset(pools.spare.len());
        let mut active = 0u64;
        let mut active_caches = 0usize;
        // First claim resident cache hits, so caches already on screen never thrash under a tight
        // budget.
        for (index, layer) in plan.iter().enumerate() {
            let rect = rect_of(layer.edges);
            if rect[2] == 0.0 || rect[3] == 0.0 || !isolate || layer.planned != Planned::Inline {
                continue;
            }
            let Some(cache) = layer.cache else { continue };
            let Some(at) = self.kept.position(pools, |t| t.cache == Some(cache)) else {
                continue;
            };
            let bytes = self.kept.held(at, pools).bytes;
            let over = active + bytes > budget || active_caches >= max_caches;
            // A cache with contents keeps its place under the budget: it can't be made again cheaply.
            if over && layer.begin + 1 < layer.end {
                continue;
            }
            if !over {
                active += bytes;
                active_caches += 1;
            }
            self.dispositions[index] = Disposition::Cached {
                rect,
                cache: (!over).then_some(cache),
            };
            self.slots[index] = Some(self.kept.swap_remove(at));
            self.moves.push(Move::Set {
                slot: index,
                from: Kept::Retained(at),
            });
        }
        // Settle every remaining layer's disposition and retained cache claims before assigning
        // targets, so an outgrown slot knows which later layers render offscreen and can take it.
        for (index, layer) in plan.iter().enumerate() {
            if matches!(self.dispositions[index], Disposition::Cached { .. }) {
                continue;
            }
            let rect = rect_of(layer.edges);
            let parent = layer.parent.map(|p| self.dispositions[p]);
            // A layer inside a cache that composites from its texture, or inside a transparent one,
            // draws nothing: what a cache kept comes from its texture.
            if layer.planned == Planned::Hidden
                || rect[2] == 0.0
                || rect[3] == 0.0
                || matches!(
                    parent,
                    Some(
                        Disposition::Skip | Disposition::Cached { .. } | Disposition::Tiled { .. }
                    )
                )
            {
                self.dispositions[index] = Disposition::Skip;
                continue;
            }
            if !isolate {
                // Without isolation (`breaker`), every group draws straight into its parent.
                self.dispositions[index] = Disposition::Inline;
                continue;
            }
            if layer.scroll_fade_blur.is_some() {
                self.dispositions[index] = Disposition::ScrollFadeBlur { rect };
                continue;
            }
            let mut bounds = rect;
            let bucket = bucket_of(bounds).0;
            let mut cache = None;
            if let Some((node, sig)) = layer.cache {
                let previous = self
                    .kept
                    .position(pools, |t| t.cache.is_some_and(|(n, _)| n == node));
                // Never publish a cache key for an empty marker-only scope (`begin + 1 == end`)
                // that missed `retained` (e.g. elided after a layer-format switch): leaving
                // `cache = None` clears it from `resident_caches` so children re-emit next frame.
                let has_contents = layer.begin + 1 < layer.end;
                let needed = u64::from(bucket[0]) * u64::from(bucket[1]) * bpp;
                if has_contents
                    && bucket[0] <= max_dim
                    && bucket[1] <= max_dim
                    && active + needed <= budget
                    && active_caches < max_caches
                {
                    active += needed;
                    active_caches += 1;
                    cache = Some((node, sig));
                    match previous {
                        // Take the target this node kept: the new bounds may only be smaller.
                        Some(at) => {
                            self.park_slot(index, pools);
                            self.slots[index] = Some(self.kept.swap_remove(at));
                            self.moves.push(Move::Set {
                                slot: index,
                                from: Kept::Retained(at),
                            });
                        }
                        None => self.trim(active, active_caches, budget, max_caches, pools),
                    }
                } else {
                    if let Some(at) = previous {
                        self.kept.swap_remove(at);
                        self.moves.push(Move::Drop(Kept::Retained(at)));
                    }
                    // Drawn like an uncached group, it only needs the part that shows.
                    bounds = rect_of(layer.vis);
                }
            }
            let additive_parent = layer
                .parent
                .is_some_and(|p| plan[p].blend == Blend::PlusLighter);
            // A clip of whole pixels with square corners and no fade is a scissor, exactly: such a
            // group draws straight into its parent too (`Renderer::draw_layer_range`). That keeps a
            // clipped pane's video in the window's own pass, where its own layer can show it.
            let scissor_clip = is_scissor_clip(layer.clip, layer.fade);
            if cache.is_none()
                && layer.shader.is_none()
                && layer.mask.is_none()
                && layer.motion_blur.is_none()
                && layer.opacity == 1.0
                && layer.blend == Blend::SourceOver
                && layer.blend_mode.is_normal()
                && !additive_parent
                && layer.blur == 0.0
                && layer.fade[3] == 0
                && scissor_clip
                && layer.turn.is_none()
                && layer.hole[3] == 0.0
            {
                self.dispositions[index] = Disposition::Inline;
                continue;
            }
            let (bucket, width, height) = bucket_of(bounds);
            self.dispositions[index] = if width == 0 || height == 0 {
                Disposition::Skip
            } else if bucket[0] > max_target || bucket[1] > max_target {
                // No texture that size can be made: drawn unisolated beats failing the frame.
                static LOGGED: std::sync::atomic::AtomicBool =
                    std::sync::atomic::AtomicBool::new(false);
                thread_local! {
                    static LAST_LISTENER_EPOCH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
                }
                let first_log = !LOGGED.load(std::sync::atomic::Ordering::Relaxed)
                    && !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed);
                let epoch = rune_core::diagnostic::listener_epoch();
                let first_emit = epoch != 0
                    && LAST_LISTENER_EPOCH.with(|last| {
                        if last.get() == epoch {
                            false
                        } else {
                            last.set(epoch);
                            true
                        }
                    });
                if first_log || first_emit {
                    let msg = format!(
                        "layer target {}x{} exceeds device max_texture_dimension_2d ({max_target}); drawing inline without layer isolation",
                        bucket[0], bucket[1],
                    );
                    if first_log {
                        eprintln!("rune: {msg}");
                    }
                    if first_emit {
                        rune_core::diagnostic::emit(
                            rune_core::diagnostic::DiagnosticSubsystem::Shader,
                            rune_core::diagnostic::DiagnosticSeverity::Degraded,
                            rune_core::diagnostic::DiagnosticCode::ShaderLayerInlineFallback,
                            None,
                            &msg,
                        );
                    }
                }
                Disposition::Inline
            } else {
                Disposition::Render {
                    rect: bounds,
                    cache,
                }
            };
        }
        self.trim(active, active_caches, budget, max_caches, pools);
        // Reconcile slots against the settled dispositions. Closed or flattened layers park their
        // targets so a menu reopens without allocating; a target that no longer fits hands off to
        // a later offscreen layer that needs it, or parks in the bounded spare pool (dropping
        // directly when larger than the format's spare cap) before the replacement is acquired.
        for (index, layer) in plan.iter().enumerate() {
            let (bounds, is_cached) = match self.dispositions[index] {
                Disposition::Cached { .. } | Disposition::Tiled { .. } => continue,
                Disposition::Skip | Disposition::Inline | Disposition::ScrollFadeBlur { .. } => {
                    self.park_slot(index, pools);
                    continue;
                }
                Disposition::Render { rect, cache } => (rect, cache.is_some()),
            };
            let (bucket, width, height) = bucket_of(bounds);
            let reserved_cache_bytes = if is_cached {
                u64::from(bucket[0]) * u64::from(bucket[1]) * bpp
            } else {
                0
            };
            let max_target_bytes = if is_cached {
                reserved_cache_bytes.saturating_add(budget.saturating_sub(active))
            } else {
                u64::MAX
            };
            let spare_fits = |t: &super::Held| {
                size_fits(t.size, width, height, bucket)
                    && u64::from(t.size[0]) * u64::from(t.size[1]) * bpp <= max_target_bytes
            };
            let mut spare_missed = false;
            while let Some(source) = self.slots[index] {
                let size = pools.held(source).size;
                let tex_bytes = u64::from(size[0]) * u64::from(size[1]) * bpp;
                if size_fits(size, width, height, bucket) && tex_bytes <= max_target_bytes {
                    if is_cached {
                        let extra = tex_bytes.saturating_sub(reserved_cache_bytes);
                        if extra > 0 {
                            active += extra;
                            self.trim(active, active_caches, budget, max_caches, pools);
                        }
                    }
                    break;
                }
                if let Some(later) = self.later_taker(index, size, pools) {
                    self.slots.swap(index, later);
                    self.moves.push(Move::Swap(index, later));
                    if plan[later].blur == 0.0 {
                        self.moves.push(Move::Unblur(later));
                    }
                    if plan[later].shader.is_none() {
                        self.moves.push(Move::Unshader(later));
                    }
                } else {
                    // Check for a fitting spare BEFORE trimming `self.parked` so parking `source`
                    // cannot LRU-evict the exact spare this layer is about to claim (e.g. two
                    // oscillating targets whose combined size exceeds `spare_cap`, while each
                    // fits on its own).
                    let spare_cap = spare_bytes_for_bpp(bpp);
                    if pools.held(source).bytes <= spare_cap {
                        if let Some(at) = self.parked.position(pools, spare_fits) {
                            self.slots[index] = None;
                            self.moves.push(Move::Park(index));
                            self.parked.push(source);
                            let claimed = self.parked.swap_remove(at);
                            self.slots[index] = Some(claimed);
                            self.moves.push(Move::Set {
                                slot: index,
                                from: Kept::Spare(at),
                            });
                            if is_cached {
                                let csize = pools.held(claimed).size;
                                let extra = (u64::from(csize[0]) * u64::from(csize[1]) * bpp)
                                    .saturating_sub(reserved_cache_bytes);
                                if extra > 0 {
                                    active += extra;
                                    self.trim(active, active_caches, budget, max_caches, pools);
                                }
                            }
                            self.trim_parked(spare_cap, pools);
                        } else {
                            self.park_slot(index, pools);
                            spare_missed = true;
                        }
                    } else {
                        self.park_slot(index, pools);
                    }
                    break;
                }
            }
            if self.slots[index].is_none() {
                let spare = (!spare_missed)
                    .then(|| self.parked.position(pools, spare_fits))
                    .flatten();
                match spare {
                    Some(at) => {
                        let claimed = self.parked.swap_remove(at);
                        self.slots[index] = Some(claimed);
                        self.moves.push(Move::Set {
                            slot: index,
                            from: Kept::Spare(at),
                        });
                        if is_cached {
                            let csize = pools.held(claimed).size;
                            let extra = (u64::from(csize[0]) * u64::from(csize[1]) * bpp)
                                .saturating_sub(reserved_cache_bytes);
                            if extra > 0 {
                                active += extra;
                                self.trim(active, active_caches, budget, max_caches, pools);
                            }
                        }
                    }
                    None => {
                        self.slots[index] = Some(Source::New(bucket));
                        self.moves.push(Move::Create {
                            slot: index,
                            size: bucket,
                        });
                    }
                }
            }
            // The scratch a blur or element shader left behind goes before the next layer makes its own texture.
            if layer.blur == 0.0 {
                self.moves.push(Move::Unblur(index));
            }
            if layer.shader.is_none() {
                self.moves.push(Move::Unshader(index));
            }
        }
    }

    /// Whether slot `index` currently holds a target that fits `width`×`height` (bucket `bucket`).
    fn slot_fits<T: Describe>(
        &self,
        index: usize,
        width: u32,
        height: u32,
        bucket: [u32; 2],
        pools: &Pools<'_, T>,
    ) -> bool {
        self.slots[index]
            .is_some_and(|source| size_fits(pools.held(source).size, width, height, bucket))
    }

    /// The first later layer in this frame that renders offscreen, does not already hold a fitting
    /// target, and can use one of `size`.
    fn later_taker<T: Describe>(
        &self,
        after: usize,
        size: [u32; 2],
        pools: &Pools<'_, T>,
    ) -> Option<usize> {
        ((after + 1)..self.dispositions.len()).find(|&later| {
            let Disposition::Render { rect, .. } = self.dispositions[later] else {
                return false;
            };
            let (bucket, width, height) = bucket_of(rect);
            !self.slot_fits(later, width, height, bucket, pools)
                && size_fits(size, width, height, bucket)
        })
    }

    /// Parks slot `index`'s target for a later layer of its size: targets larger than the format's
    /// spare cap (`spare_bytes_for_bpp(pools.bpp)`) drop directly without evicting smaller warm
    /// spares; otherwise, what pushes `spare` past that cap drops least recently used first.
    fn park_slot<T: Describe>(&mut self, index: usize, pools: &Pools<'_, T>) {
        let Some(source) = self.slots[index].take() else {
            return;
        };
        let spare_cap = spare_bytes_for_bpp(pools.bpp);
        if pools.held(source).bytes > spare_cap {
            self.moves.push(Move::DropSlot(index));
            return;
        }
        self.moves.push(Move::Park(index));
        self.parked.push(source);
        self.trim_parked(spare_cap, pools);
    }

    /// Evicts least recently used spares until `self.parked` fits within `spare_cap` and
    /// `MAX_SPARE_TARGETS`.
    fn trim_parked<T: Describe>(&mut self, spare_cap: u64, pools: &Pools<'_, T>) {
        let mut bytes = self.parked.bytes(pools);
        while bytes > spare_cap || self.parked.len as usize > MAX_SPARE_TARGETS {
            let oldest = self.parked.oldest(pools);
            bytes -= self.parked.held(oldest, pools).bytes;
            self.parked.swap_remove(oldest);
            self.moves.push(Move::Drop(Kept::Spare(oldest)));
        }
    }

    /// Drops the least recently used kept targets until both the byte budget left after `active`
    /// and `max_caches` left after `active_caches` hold them.
    fn trim<T: Describe>(
        &mut self,
        active: u64,
        active_caches: usize,
        budget: u64,
        max_caches: usize,
        pools: &Pools<'_, T>,
    ) {
        let available = budget.saturating_sub(active);
        let max_kept = max_caches.saturating_sub(active_caches);
        let mut bytes = self.kept.bytes(pools);
        while bytes > available || self.kept.len as usize > max_kept {
            let oldest = self.kept.oldest(pools);
            bytes -= self.kept.held(oldest, pools).bytes;
            self.kept.swap_remove(oldest);
            self.moves.push(Move::Drop(Kept::Retained(oldest)));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::NO_CLIP;

    enum TestTarget {}

    impl Describe for TestTarget {
        fn held(&self) -> super::super::Held {
            match *self {}
        }
    }

    fn oversized_layer() -> Layer {
        let rect = [0.0, 0.0, 256.0, 256.0];
        Layer {
            begin: 0,
            end: 2,
            parent: None,
            edges: rect,
            vis: rect,
            clip: NO_CLIP,
            limit: NO_CLIP,
            fade: [0; 4],
            opacity: 0.5,
            blend: Blend::SourceOver,
            blend_mode: rune_core::BlendMode::Normal,
            blur: 0.0,
            shader: None,
            mask: None,
            motion_blur: None,
            motion_blur_reach: [0.0; 2],
            scroll_fade_blur: None,
            support: 0.0,
            cache: None,
            cached_hit: false,
            planned: Planned::Inline,
            turn: None,
            free: false,
            hw_bilinear: false,
            frame: rect,
            hole: [0.0; 4],
        }
    }

    #[test]
    fn inline_fallback_diagnostic_reemits_for_newly_installed_tap() {
        let plan = [oversized_layer()];
        let pools: Pools<'_, TestTarget> = Pools {
            slots: &[None],
            retained: &[],
            spare: &[],
            bpp: 4,
        };
        let mut planner = Planner::default();
        let tid = std::thread::current().id();

        let first_seen = Arc::new(Mutex::new(Vec::new()));
        let first_sink = Arc::clone(&first_seen);
        let first_guard = rune_core::diagnostic::tap_diagnostics(move |diag| {
            if std::thread::current().id() == tid
                && diag.code() == rune_core::diagnostic::DiagnosticCode::ShaderLayerInlineFallback
            {
                rune_core::sync::lock_unpoisoned(&first_sink).push(diag.message().to_owned());
            }
        });
        planner.decide(&plan, &pools, 64 * 1024, true, 128, 128);
        assert_eq!(planner.dispositions[0], Disposition::Inline);
        planner.decide(&plan, &pools, 64 * 1024, true, 128, 128);
        drop(first_guard);
        assert_eq!(
            rune_core::sync::lock_unpoisoned(&first_seen).len(),
            1,
            "first tap must receive ShaderLayerInlineFallback once",
        );

        let second_seen = Arc::new(Mutex::new(Vec::new()));
        let second_sink = Arc::clone(&second_seen);
        let second_guard = rune_core::diagnostic::tap_diagnostics(move |diag| {
            if std::thread::current().id() == tid
                && diag.code() == rune_core::diagnostic::DiagnosticCode::ShaderLayerInlineFallback
            {
                rune_core::sync::lock_unpoisoned(&second_sink).push(diag.message().to_owned());
            }
        });
        planner.decide(&plan, &pools, 64 * 1024, true, 128, 128);
        planner.decide(&plan, &pools, 64 * 1024, true, 128, 128);
        drop(second_guard);
        assert_eq!(
            rune_core::sync::lock_unpoisoned(&second_seen).len(),
            1,
            "newly installed tap must still receive ShaderLayerInlineFallback once",
        );
    }
}
