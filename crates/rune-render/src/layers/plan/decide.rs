//! Per-frame layer decisions and target pool assignments.

use super::{
    BUCKET, Describe, Disposition, Kept, Layer, Move, Planned, Planner, Pools, Source, bucket_of,
    is_scissor_clip, rect_of,
};
use crate::Blend;
#[cfg(any(test, feature = "test-hooks"))]
use crate::layers::MAX_RETAINED_TARGETS;
#[cfg(test)]
use crate::layers::spare_bytes_for_bpp;
use crate::layers::SparePolicy;

/// Whether a target of `size` fits a layer drawing `width`×`height` (bucket `bucket`), used alike
/// when keeping a slot's target, handing one to a later layer, and claiming a parked spare.
/// Exact-bucket targets always fit even when bucket rounding alone exceeds twice the layer's area,
/// and the 2x area cap floors each axis to one bucket so tiny or thin layers keep a spare they
/// claimed and do not thrash on every step.
/// Buckets `bounds` to 64-pixel steps clamped to `max_target` so layers up to the device limit
/// allocate within `max_target` instead of overflowing due to bucket rounding.
#[inline]
fn clamped_bucket_of(bounds: [f32; 4], max_target: u32) -> ([u32; 2], u32, u32) {
    let (raw, width, height) = bucket_of(bounds);
    ([raw[0].min(max_target), raw[1].min(max_target)], width, height)
}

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
            SparePolicy::STANDARD,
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
        spare_policy: SparePolicy,
        isolate: bool,
        max_dim: u32,
        max_target: u32,
    ) {
        let bpp = pools.bpp;
        let spare_cap = spare_policy.max_bytes_for_bpp(bpp);
        let max_spare_targets = spare_policy.max_targets;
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
        let mut parked_needs_trim = false;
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
        // Any layer directly scoping a visible non-normal `BlendMode` child must keep its own
        // transparent offscreen backing instead of inlining into an opaque parent pass. Allocate
        // the flag table only when at least one visible layer uses a non-normal blend mode.
        let mut scopes_blend: Option<Vec<bool>> = None;
        for layer in plan {
            if layer.blend_mode.is_normal() || layer.planned == Planned::Hidden {
                continue;
            }
            let r = rect_of(layer.edges);
            if r[2] == 0.0 || r[3] == 0.0 {
                continue;
            }
            if let Some(p) = layer.parent {
                let flags = scopes_blend.get_or_insert_with(|| vec![false; plan.len()]);
                flags[p] = true;
            }
        }
        // Tracks isolation layers that scoped a non-normal `BlendMode` child but still exceeded
        // `max_target` even after clamping to `vis` and had to fall back to `Disposition::Inline`.
        // Their direct non-normal blend children are skipped rather than leaking onto the opaque
        // backdrop. Allocated only on that rare overflow path.
        let mut overflowed_blend_parent: Option<Vec<bool>> = None;
        // Settle every remaining layer's disposition and retained cache claims before assigning
        // targets, so an outgrown slot knows which later layers render offscreen and can take it.
        for (index, layer) in plan.iter().enumerate() {
            if matches!(self.dispositions[index], Disposition::Cached { .. }) {
                continue;
            }
            let rect = rect_of(layer.edges);
            let parent = layer.parent.map(|p| self.dispositions[p]);
            let parent_overflowed_blend = !layer.blend_mode.is_normal()
                && layer
                    .parent
                    .is_some_and(|p| overflowed_blend_parent.as_ref().is_some_and(|f| f[p]));
            // A layer inside a cache that composites from its texture, or inside a transparent one,
            // draws nothing: what a cache kept comes from its texture.
            if layer.planned == Planned::Hidden
                || rect[2] == 0.0
                || rect[3] == 0.0
                || parent_overflowed_blend
                || matches!(
                    parent,
                    Some(
                        Disposition::Skip
                            | Disposition::Cached { .. }
                            | Disposition::Tiled { .. }
                            | Disposition::InlineCutout(_)
                    )
                )
            {
                self.dispositions[index] = Disposition::Skip;
                continue;
            }
            match layer.inline_cutout {
                super::super::cutout::InlineCutout::Root(slot) => {
                    self.dispositions[index] = Disposition::InlineCutout(slot);
                    continue;
                }
                super::super::cutout::InlineCutout::Child => {
                    self.dispositions[index] = Disposition::Skip;
                    continue;
                }
                super::super::cutout::InlineCutout::None => {}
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
            if layer.blur_atlas {
                self.dispositions[index] = Disposition::BlurAtlas { rect };
                continue;
            }
            let mut bounds = rect;
            let (bucket, width, height) = bucket_of(bounds);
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
                        // Take the target this node kept when it fits (or when `slots[index]` is
                        // empty/oversized). Defer spare-pool LRU trimming until Pass 3 so parking
                        // an existing slot cannot evict a fitting spare needed later this frame.
                        Some(at) => {
                            let prev = self.kept.held(at, pools);
                            let prev_kept_bytes = if layer.blur == 0.0 && layer.shader.is_none() {
                                u64::from(prev.size[0]) * u64::from(prev.size[1]) * bpp
                            } else {
                                prev.bytes
                            };
                            let prev_fits = size_fits(prev.size, width, height, bucket)
                                && (prev.size == bucket
                                    || prev_kept_bytes
                                        <= needed.saturating_add(budget.saturating_sub(active)));
                            let slot_empty_or_oversized = self.slots[index]
                                .is_none_or(|s| pools.held(s).bytes > spare_cap);
                            if prev_fits || slot_empty_or_oversized {
                                if self.park_slot_untrimmed(index, spare_cap, pools) {
                                    parked_needs_trim = true;
                                }
                                self.slots[index] = Some(self.kept.swap_remove(at));
                                self.moves.push(Move::Set {
                                    slot: index,
                                    from: Kept::Retained(at),
                                });
                            } else {
                                self.kept.swap_remove(at);
                                self.moves.push(Move::Drop(Kept::Retained(at)));
                            }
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
            let has_blend_child = scopes_blend.as_ref().is_some_and(|flags| flags[index]);
            if cache.is_none()
                && layer.shader.is_none()
                && layer.mask.is_none()
                && layer.motion_blur.is_none() && layer.drop_shadow.is_none()
                && layer.opacity == 1.0
                && layer.blend == Blend::SourceOver
                && layer.blend_mode.is_normal()
                && !layer.isolated
                && !has_blend_child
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
            let (_, mut width, mut height) = clamped_bucket_of(bounds, max_target);
            // If an uncached layer's full bounds exceed `max_target` while its visible/clipped
            // rect fits, clamp to `vis` so isolation (especially for Porter-Duff children) stays
            // intact instead of falling back to `Disposition::Inline`.
            if cache.is_none() && (width > max_target || height > max_target) {
                let vis_bounds = rect_of(layer.vis);
                let (_, vw, vh) = clamped_bucket_of(vis_bounds, max_target);
                if vw > 0 && vh > 0 && vw <= max_target && vh <= max_target {
                    bounds = vis_bounds;
                    width = vw;
                    height = vh;
                }
            }
            self.dispositions[index] = if width == 0 || height == 0 {
                Disposition::Skip
            } else if width > max_target || height > max_target {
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
                        "layer target {width}x{height} exceeds device max_texture_dimension_2d ({max_target}); drawing inline without layer isolation",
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
                if has_blend_child {
                    let flags = overflowed_blend_parent.get_or_insert_with(|| vec![false; plan.len()]);
                    flags[index] = true;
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
                Disposition::Skip | Disposition::Inline | Disposition::InlineCutout(_) | Disposition::ScrollFadeBlur { .. } | Disposition::BlurAtlas { .. } => {
                    if self.park_slot_untrimmed(index, spare_cap, pools) {
                        parked_needs_trim = true;
                    }
                    continue;
                }
                Disposition::Render { rect, cache } => (rect, cache.is_some()),
            };
            let (bucket, width, height) = clamped_bucket_of(bounds, max_target);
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
            // Retained bytes that remain attached after `Move::Unblur` / `Move::Unshader`.
            let kept_bytes_of = |t: &super::Held| {
                if layer.blur == 0.0 && layer.shader.is_none() {
                    u64::from(t.size[0]) * u64::from(t.size[1]) * bpp
                } else {
                    t.bytes
                }
            };
            let fits_cache_budget =
                |t: &super::Held| !is_cached || kept_bytes_of(t) <= max_target_bytes;
            let spare_fits =
                |t: &super::Held| size_fits(t.size, width, height, bucket) && fits_cache_budget(t);
            // An exact-bucket blurred/shaded target cannot be shrunk by `Move::Create` (which
            // allocates the same `bucket` and attaches the same scratch), so accept it as a
            // fallback; when another active cache is already committed (`active_caches > 1`),
            // decline cache retention on this layer so `active` never exceeds `budget`.
            let exact_bucket_fallback = |t: &super::Held| {
                is_cached && t.size == bucket && kept_bytes_of(t) > max_target_bytes
            };
            let mut spare_missed = false;
            while let Some(source) = self.slots[index] {
                let held = pools.held(source);
                if size_fits(held.size, width, height, bucket)
                    && (fits_cache_budget(&held) || exact_bucket_fallback(&held))
                {
                    if is_cached {
                        let extra = kept_bytes_of(&held).saturating_sub(reserved_cache_bytes);
                        if extra > budget.saturating_sub(active) && active_caches > 1 {
                            if let Disposition::Render { cache, .. } = &mut self.dispositions[index]
                            {
                                *cache = None;
                            }
                            active -= reserved_cache_bytes;
                            active_caches -= 1;
                        } else if extra > 0 {
                            active += extra;
                            self.trim(active, active_caches, budget, max_caches, pools);
                        }
                    }
                    break;
                }
                if let Some(later) = self.later_taker(index, held.size, max_target, pools) {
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
                    // fits on its own). Defer `trim_parked` until before any `Move::Create` or
                    // end of Pass 3 so later layers can still claim their spares first.
                    if held.bytes <= spare_cap {
                        let at = self
                            .parked
                            .position(pools, spare_fits)
                            .or_else(|| self.parked.position(pools, exact_bucket_fallback));
                        if let Some(at) = at {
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
                                let cheld = pools.held(claimed);
                                let extra =
                                    kept_bytes_of(&cheld).saturating_sub(reserved_cache_bytes);
                                if extra > budget.saturating_sub(active) && active_caches > 1 {
                                    if let Disposition::Render { cache, .. } =
                                        &mut self.dispositions[index]
                                    {
                                        *cache = None;
                                    }
                                    active -= reserved_cache_bytes;
                                    active_caches -= 1;
                                } else if extra > 0 {
                                    active += extra;
                                    self.trim(active, active_caches, budget, max_caches, pools);
                                }
                            }
                            parked_needs_trim = true;
                        } else {
                            if self.park_slot_untrimmed(index, spare_cap, pools) {
                                parked_needs_trim = true;
                            }
                            spare_missed = true;
                        }
                    } else {
                        // Oversized target drops directly without touching `self.parked` or
                        // clearing an already-pending `parked_needs_trim`.
                        self.slots[index] = None;
                        self.moves.push(Move::DropSlot(index));
                    }
                    break;
                }
            }
            if self.slots[index].is_none() {
                let spare = (!spare_missed)
                    .then(|| {
                        self.parked
                            .position(pools, spare_fits)
                            .or_else(|| self.parked.position(pools, exact_bucket_fallback))
                    })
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
                            let cheld = pools.held(claimed);
                            let extra = kept_bytes_of(&cheld).saturating_sub(reserved_cache_bytes);
                            if extra > budget.saturating_sub(active) && active_caches > 1 {
                                if let Disposition::Render { cache, .. } =
                                    &mut self.dispositions[index]
                                {
                                    *cache = None;
                                }
                                active -= reserved_cache_bytes;
                                active_caches -= 1;
                            } else if extra > 0 {
                                active += extra;
                                self.trim(active, active_caches, budget, max_caches, pools);
                            }
                        }
                    }
                    None => {
                        if parked_needs_trim {
                            self.trim_parked(spare_cap, max_spare_targets, pools);
                            parked_needs_trim = false;
                        }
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
        if parked_needs_trim {
            self.trim_parked(spare_cap, max_spare_targets, pools);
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
        max_target: u32,
        pools: &Pools<'_, T>,
    ) -> Option<usize> {
        ((after + 1)..self.dispositions.len()).find(|&later| {
            let Disposition::Render { rect, .. } = self.dispositions[later] else {
                return false;
            };
            let (bucket, width, height) = clamped_bucket_of(rect, max_target);
            !self.slot_fits(later, width, height, bucket, pools)
                && size_fits(size, width, height, bucket)
        })
    }

    /// Parks slot `index`'s target into `self.parked` without running spare-pool LRU eviction yet
    /// (dropping it directly if it exceeds `spare_cap`). Returns `true` when a target was pushed
    /// onto `self.parked` and a subsequent `trim_parked` is required.
    fn park_slot_untrimmed<T: Describe>(
        &mut self,
        index: usize,
        spare_cap: u64,
        pools: &Pools<'_, T>,
    ) -> bool {
        let Some(source) = self.slots[index].take() else {
            return false;
        };
        if pools.held(source).bytes > spare_cap {
            self.moves.push(Move::DropSlot(index));
            return false;
        }
        self.moves.push(Move::Park(index));
        self.parked.push(source);
        true
    }

    /// Evicts least recently used spares until `self.parked` fits within `spare_cap` and
    /// `max_spare_targets`.
    fn trim_parked<T: Describe>(
        &mut self,
        spare_cap: u64,
        max_spare_targets: usize,
        pools: &Pools<'_, T>,
    ) {
        let mut bytes = self.parked.bytes(pools);
        while bytes > spare_cap || self.parked.len as usize > max_spare_targets {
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
            isolated: false,
            blur: 0.0,
            blur_atlas: false,
            shader: None,
            mask: None,
            motion_blur: None,
            motion_blur_reach: [0.0; 2], drop_shadow: None, drop_shadow_reach: [0.0; 4],
            scroll_fade_blur: None, fade_stops: None,
            support: 0.0,
            cache: None,
            cached_hit: false,
            planned: Planned::Inline,
            turn: None,
            free: false,
            hw_bilinear: false,
            frame: rect,
            hole: [0.0; 4],
            inline_cutout: super::super::cutout::InlineCutout::None,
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

    #[derive(Clone, Copy)]
    struct HeldTarget(super::super::Held);

    impl Describe for HeldTarget {
        fn held(&self) -> super::super::Held {
            self.0
        }
    }

    fn layer_with(w: f32, h: f32, opacity: f32, blur: f32, cache: Option<(u64, u64)>) -> Layer {
        let rect = [0.0, 0.0, w, h];
        Layer {
            edges: rect,
            vis: rect,
            frame: rect,
            opacity,
            blur,
            cache,
            ..oversized_layer()
        }
    }

    #[test]
    fn cached_older_sig_does_not_evict_needed_spare_under_sdr_cap() {
        let mk = |size: [u32; 2], cache: Option<(u64, u64)>, last_used: u64| {
            HeldTarget(super::super::Held {
                size,
                bytes: u64::from(size[0]) * u64::from(size[1]) * 4,
                cache,
                last_used,
                content: [0.0; 2],
            })
        };
        let mut planner = Planner::default();
        let budget = crate::layers::default_cache_budget_for_bpp(4);

        // 1. Older-signature retained target (1536x1024, 6 MiB) does NOT fit new 1024x1536 bounds,
        //    slot 0 holds a 6 MiB target, and spare[0] holds the exact 1024x1536 (6 MiB) target.
        //    Pass 2 must not park-and-trim slot 0 before Pass 3 claims spare[0] (6+6 > 8 MiB cap).
        let slots = [Some(mk([1536, 1024], None, 2))];
        let retained = [mk([1536, 1024], Some((7, 1)), 1)];
        let spare = [mk([1024, 1536], None, 1)];
        let pools = Pools {
            slots: &slots,
            retained: &retained,
            spare: &spare,
            bpp: 4,
        };
        let plan = [layer_with(1024.0, 1536.0, 1.0, 0.0, Some((7, 2)))];
        planner.decide(&plan, &pools, budget, true, 4096, 16384);
        assert!(
            planner.moves.contains(&Move::Drop(Kept::Retained(0))),
            "stale non-fitting retained target drops: {:?}",
            planner.moves,
        );
        assert!(
            planner.moves.contains(&Move::Park(0))
                && planner.moves.contains(&Move::Set {
                    slot: 0,
                    from: Kept::Spare(0),
                }),
            "slot 0 parks and reclaims exact 1024x1536 spare: {:?}",
            planner.moves,
        );
        assert!(
            !planner
                .moves
                .iter()
                .any(|m| matches!(m, Move::Create { .. } | Move::Drop(Kept::Spare(_)))),
            "must neither recreate nor evict needed spare: {:?}",
            planner.moves,
        );

        // 2. Older-signature retained target (64x64) DOES fit layer 0 while slot 0 holds a 6 MiB
        //    target and layer 1 needs spare[0] (6 MiB): deferred spare trim keeps spare[0] alive.
        let slots = [Some(mk([1536, 1024], None, 2)), None];
        let retained = [mk([64, 64], Some((7, 1)), 1)];
        let spare = [mk([1024, 1536], None, 1)];
        let pools = Pools {
            slots: &slots,
            retained: &retained,
            spare: &spare,
            bpp: 4,
        };
        let plan = [
            layer_with(64.0, 64.0, 1.0, 0.0, Some((7, 2))),
            layer_with(1024.0, 1536.0, 0.5, 0.0, None),
        ];
        planner.decide(&plan, &pools, budget, true, 4096, 16384);
        assert!(
            planner.moves.contains(&Move::Set {
                slot: 0,
                from: Kept::Retained(0),
            }) && planner.moves.contains(&Move::Set {
                slot: 1,
                from: Kept::Spare(0),
            }),
            "layer 0 takes retained and layer 1 reclaims spare[0]: {:?}",
            planner.moves,
        );
        assert!(
            !planner
                .moves
                .iter()
                .any(|m| matches!(m, Move::Create { .. } | Move::Drop(Kept::Spare(_)))),
            "deferred spare trim avoids evicting spare[0]: {:?}",
            planner.moves,
        );
    }

    #[test]
    fn blurred_cached_layer_accounts_retained_blur_scratch_in_cache_budget() {
        let mut planner = Planner::default();
        // 128x64 HDR texture (64 KiB) + same-size blur scratch (64 KiB) = 128 KiB total.
        let blurred_spare = [HeldTarget(super::super::Held {
            size: [128, 64],
            bytes: 128 * 1024,
            cache: None,
            last_used: 1,
            content: [0.0; 2],
        })];
        let empty_slots = [None];

        // 1. Blurred 64x64 cached layer under 64 KiB budget must skip 128 KiB blurred spare.
        let pools = Pools {
            slots: &empty_slots,
            retained: &[],
            spare: &blurred_spare,
            bpp: 8,
        };
        let blurred_cache = [layer_with(64.0, 64.0, 1.0, 2.0, Some((9, 1)))];
        planner.decide(&blurred_cache, &pools, 64 * 1024, true, 4096, 16384);
        assert!(
            planner.moves.contains(&Move::Create {
                slot: 0,
                size: [64, 64],
            }) && !planner.moves.iter().any(|m| matches!(
                m,
                Move::Set {
                    from: Kept::Spare(_),
                    ..
                }
            )),
            "blurred 64x64 cache must not claim 128 KiB blurred spare past 64 KiB budget: {:?}",
            planner.moves,
        );

        // 2. Unblurred 64x64 cached layer under 64 KiB budget drops the blur scratch (`Move::Unblur`),
        //    leaving 64 KiB texture bytes which fits the 64 KiB budget.
        let unblurred_cache = [layer_with(64.0, 64.0, 1.0, 0.0, Some((9, 1)))];
        planner.decide(&unblurred_cache, &pools, 64 * 1024, true, 4096, 16384);
        assert!(
            planner.moves.contains(&Move::Set {
                slot: 0,
                from: Kept::Spare(0),
            }) && planner.moves.contains(&Move::Unblur(0))
                && !planner
                    .moves
                    .iter()
                    .any(|m| matches!(m, Move::Create { .. })),
            "unblurred cache reclaims spare and unblurs to 64 KiB: {:?}",
            planner.moves,
        );

        // 3. Blurred 64x64 cached layer under 128 KiB budget claims the 128 KiB blurred spare and
        //    charges the full 96 KiB extra so an existing 32 KiB retained cache is trimmed.
        let retained = [HeldTarget(super::super::Held {
            size: [64, 64],
            bytes: 32 * 1024,
            cache: Some((8, 1)),
            last_used: 1,
            content: [0.0; 2],
        })];
        let pools_roomy = Pools {
            slots: &empty_slots,
            retained: &retained,
            spare: &blurred_spare,
            bpp: 8,
        };
        planner.decide(&blurred_cache, &pools_roomy, 128 * 1024, true, 4096, 16384);
        assert!(
            planner.moves.contains(&Move::Set {
                slot: 0,
                from: Kept::Spare(0),
            }) && planner.moves.contains(&Move::Drop(Kept::Retained(0))),
            "claiming 128 KiB blurred spare under 128 KiB budget must trim retained cache: {:?}",
            planner.moves,
        );

        // 4. Exact-bucket 64x64 HDR blurred target (64 KiB = 32 KiB tex + 32 KiB blur scratch)
        //    under a 64 KiB budget charges its extra 32 KiB scratch and trims another 32 KiB
        //    retained entry so active + retained stays <= 64 KiB.
        let exact_blurred_spare = [HeldTarget(super::super::Held {
            size: [64, 64],
            bytes: 64 * 1024,
            cache: None,
            last_used: 1,
            content: [0.0; 2],
        })];
        let pools_exact = Pools {
            slots: &empty_slots,
            retained: &retained,
            spare: &exact_blurred_spare,
            bpp: 8,
        };
        planner.decide(&blurred_cache, &pools_exact, 64 * 1024, true, 4096, 16384);
        assert!(
            planner.moves.contains(&Move::Set {
                slot: 0,
                from: Kept::Spare(0),
            }) && planner.moves.contains(&Move::Drop(Kept::Retained(0))),
            "exact-bucket 64x64 blurred spare must charge 32 KiB scratch and trim retained: {:?}",
            planner.moves,
        );

        // 5. Active 32 KiB cache (layer 0) + exact-bucket 64x64 HDR blurred target (layer 1,
        //    64 KiB with blur scratch) under a 64 KiB budget: layer 1 reuses the exact-bucket
        //    spare without recreating, and declines cache retention (`cache: None`) so active
        //    caches stay at 32 KiB <= 64 KiB instead of committing 96 KiB > 64 KiB.
        let two_slots = [None, None];
        let pools_active = Pools {
            slots: &two_slots,
            retained: &retained,
            spare: &exact_blurred_spare,
            bpp: 8,
        };
        let two_cached = [
            layer_with(64.0, 64.0, 1.0, 0.0, Some((8, 1))),
            layer_with(64.0, 64.0, 1.0, 2.0, Some((9, 1))),
        ];
        planner.decide(&two_cached, &pools_active, 64 * 1024, true, 4096, 16384);
        assert!(
            matches!(
                planner.dispositions[0],
                Disposition::Cached {
                    cache: Some((8, 1)),
                    ..
                }
            ),
            "active layer 0 cache stays retained: {:?}",
            planner.dispositions,
        );
        assert!(
            matches!(
                planner.dispositions[1],
                Disposition::Render { cache: None, .. }
            ),
            "layer 1 must decline cache retention rather than exceed 64 KiB active budget: {:?}",
            planner.dispositions,
        );
        assert!(
            planner.moves.contains(&Move::Set {
                slot: 1,
                from: Kept::Spare(0),
            }) && !planner
                .moves
                .iter()
                .any(|m| matches!(m, Move::Create { .. })),
            "layer 1 reuses exact-bucket blurred spare without recreating: {:?}",
            planner.moves,
        );
    }

    #[test]
    fn oversized_slot_drop_preserves_pending_spare_trim_to_sdr_cap() {
        let mk = |size: [u32; 2], cache: Option<(u64, u64)>, last_used: u64| {
            HeldTarget(super::super::Held {
                size,
                bytes: u64::from(size[0]) * u64::from(size[1]) * 4,
                cache,
                last_used,
                content: [0.0; 2],
            })
        };
        let mut planner = Planner::default();
        let budget = crate::layers::default_cache_budget_for_bpp(4);
        let spare_cap = spare_bytes_for_bpp(4);

        // Pass 2 parks slot 0 (1536x1024 = 6 MiB, last_used=2) beside spare[0] (1024x1536 = 6 MiB,
        // last_used=1) while putting retained[0] (64x64) into slot 0 -> 12 MiB parked (> 8 MiB).
        // Slot 1 holds an oversized 2048x2048 SDR target (16 MiB > 8 MiB cap) and resizes to 128x64
        // (claiming small spare[1], so no Move::Create runs). End-of-pass trim MUST still evict
        // spare[0] so final parked bytes stay <= 8 MiB!
        let slots = [
            Some(mk([1536, 1024], None, 2)),
            Some(mk([2048, 2048], None, 3)),
        ];
        let retained = [mk([64, 64], Some((7, 1)), 1)];
        let spare = [mk([1024, 1536], None, 1), mk([128, 64], None, 2)];
        let pools = Pools {
            slots: &slots,
            retained: &retained,
            spare: &spare,
            bpp: 4,
        };
        let plan = [
            layer_with(64.0, 64.0, 1.0, 0.0, Some((7, 2))),
            layer_with(128.0, 64.0, 0.5, 0.0, None),
        ];
        planner.decide(&plan, &pools, budget, true, 4096, 16384);
        assert!(
            planner.moves.contains(&Move::DropSlot(1)),
            "oversized slot 1 drops directly: {:?}",
            planner.moves,
        );
        assert!(
            planner.moves.contains(&Move::Set {
                slot: 1,
                from: Kept::Spare(1),
            }),
            "slot 1 claims fitting small spare: {:?}",
            planner.moves,
        );
        assert!(
            planner.moves.contains(&Move::Drop(Kept::Spare(0))),
            "end-of-pass trim must still evict oldest 6 MiB spare to stay <= 8 MiB: {:?}",
            planner.moves,
        );

        // Replay moves and assert final spare pool stays strictly within `spare_cap`.
        let mut live_slots = slots.to_vec();
        let mut live_retained = retained.to_vec();
        let mut live_spare = spare.to_vec();
        for &m in &planner.moves {
            match m {
                Move::Park(s) => {
                    if let Some(t) = live_slots[s].take() {
                        live_spare.push(t);
                    }
                }
                Move::DropSlot(s) => live_slots[s] = None,
                Move::Set {
                    slot,
                    from: Kept::Retained(at),
                } => live_slots[slot] = Some(live_retained.swap_remove(at)),
                Move::Set {
                    slot,
                    from: Kept::Spare(at),
                } => live_slots[slot] = Some(live_spare.swap_remove(at)),
                Move::Drop(Kept::Spare(at)) => {
                    live_spare.swap_remove(at);
                }
                Move::Drop(Kept::Retained(at)) => {
                    live_retained.swap_remove(at);
                }
                _ => {}
            }
        }
        let final_spare_bytes: u64 = live_spare.iter().map(|t| t.0.bytes).sum();
        assert!(
            final_spare_bytes <= spare_cap,
            "final spare bytes {final_spare_bytes} must be <= {spare_cap}",
        );
    }

    #[test]
    fn mobile_tbdr_inline_transition_parks_and_reclaims_fullscreen_sheet_spare() {
        let mk = |size: [u32; 2], last_used: u64| {
            HeldTarget(super::super::Held {
                size,
                bytes: u64::from(size[0]) * u64::from(size[1]) * 4,
                cache: None,
                last_used,
                content: [0.0; 2],
            })
        };
        let sheet_bucket = [1280u32, 2752u32]; // 1220x2712 rounded to 64 px = 13.44 MiB SDR
        let budget = crate::layers::default_cache_budget_for_bpp(4);
        let inline_plan = [layer_with(1220.0, 2712.0, 1.0, 0.0, None)];
        let offscreen_plan = [layer_with(1220.0, 2712.0, 0.9, 0.0, None)];

        // 1. MOBILE_TBDR (16 MiB SDR cap): Offscreen -> Inline parks the 13.44 MiB target instead
        //    of dropping it, and Inline -> Offscreen reclaims it from Spare without Move::Create.
        let mut planner = Planner::default();
        let slots_open = [Some(mk(sheet_bucket, 1))];
        let pools_inline = Pools {
            slots: &slots_open,
            retained: &[],
            spare: &[],
            bpp: 4,
        };
        planner.decide_with_target_cap(
            &inline_plan,
            &pools_inline,
            budget,
            MAX_RETAINED_TARGETS,
            SparePolicy::MOBILE_TBDR,
            true,
            4096,
            16384,
        );
        assert_eq!(planner.dispositions, [Disposition::Inline]);
        assert!(
            planner.moves.contains(&Move::Park(0)),
            "MOBILE_TBDR must park 1220x2712 target on Offscreen -> Inline: {:?}",
            planner.moves,
        );
        assert!(
            !planner.moves.contains(&Move::DropSlot(0)),
            "MOBILE_TBDR must not drop 1220x2712 target on Offscreen -> Inline: {:?}",
            planner.moves,
        );
        assert!(
            !planner.moves.contains(&Move::Drop(Kept::Spare(0))),
            "MOBILE_TBDR must not trim parked 13.44 MiB spare: {:?}",
            planner.moves,
        );

        let slots_empty: [Option<HeldTarget>; 1] = [None];
        let spare_parked = [mk(sheet_bucket, 1)];
        let pools_reopen = Pools {
            slots: &slots_empty,
            retained: &[],
            spare: &spare_parked,
            bpp: 4,
        };
        planner.decide_with_target_cap(
            &offscreen_plan,
            &pools_reopen,
            budget,
            MAX_RETAINED_TARGETS,
            SparePolicy::MOBILE_TBDR,
            true,
            4096,
            16384,
        );
        assert!(
            planner.moves.contains(&Move::Set {
                slot: 0,
                from: Kept::Spare(0),
            }),
            "MOBILE_TBDR must reclaim parked 1220x2712 target on Inline -> Offscreen: {:?}",
            planner.moves,
        );
        assert!(
            !planner.moves.iter().any(|m| matches!(m, Move::Create { .. })),
            "MOBILE_TBDR must not allocate a fresh texture on reopen: {:?}",
            planner.moves,
        );

        // 2. Desktop STANDARD (8 MiB SDR) and INTEGRATED_GPU (2 MiB SDR) keep dropping 13.44 MiB.
        for policy in [SparePolicy::STANDARD, SparePolicy::INTEGRATED_GPU] {
            planner.decide_with_target_cap(
                &inline_plan,
                &pools_inline,
                budget,
                MAX_RETAINED_TARGETS,
                policy,
                true,
                4096,
                16384,
            );
            assert!(
                planner.moves.contains(&Move::DropSlot(0)),
                "{policy:?} must drop 13.44 MiB target on Offscreen -> Inline: {:?}",
                planner.moves,
            );
        }
    }

    fn plain_scissor_layer(
        begin: u32,
        end: u32,
        parent: Option<usize>,
        edges: [f32; 4],
        clip: [f32; 4],
        blend_mode: rune_core::BlendMode,
        isolated: bool,
    ) -> Layer {
        Layer {
            begin,
            end,
            parent,
            edges,
            vis: edges,
            clip,
            opacity: 1.0,
            blend_mode,
            isolated,
            frame: edges,
            ..oversized_layer()
        }
    }

    #[test]
    fn outer_scissor_layer_isolates_for_porter_duff_child_and_explicit_flag_but_inlines_normal() {
        use rune_core::BlendMode;

        let outer_bounds = [100.0, 100.0, 500.0, 180.0];
        let inner_bounds = [100.0, 100.0, 500.0, 180.0];
        let mut planner = Planner::default();

        // 1. Integer-aligned outer layer + BlendMode::Normal child: both stay Disposition::Inline.
        let normal_plan = [
            plain_scissor_layer(0, 5, None, outer_bounds, outer_bounds, BlendMode::Normal, false),
            plain_scissor_layer(2, 4, Some(0), inner_bounds, NO_CLIP, BlendMode::Normal, false),
        ];
        let slots2: [Option<TestTarget>; 2] = [None, None];
        let pools2 = Pools { slots: &slots2, retained: &[], spare: &[], bpp: 4 };
        planner.decide(&normal_plan, &pools2, 64 << 20, true, 4096, 8192);
        assert_eq!(planner.dispositions, vec![Disposition::Inline, Disposition::Inline]);

        // 2. Same outer layer + any non-normal BlendMode child: outer MUST NOT inline!
        for mode in [
            BlendMode::SrcAtop,
            BlendMode::SrcIn,
            BlendMode::DstIn,
            BlendMode::DstOut,
            BlendMode::Xor,
            BlendMode::Multiply,
        ] {
            let plan = [
                plain_scissor_layer(0, 5, None, outer_bounds, outer_bounds, BlendMode::Normal, false),
                plain_scissor_layer(2, 4, Some(0), inner_bounds, NO_CLIP, mode, false),
            ];
            planner.decide(&plan, &pools2, 64 << 20, true, 4096, 8192);
            assert!(
                matches!(planner.dispositions[0], Disposition::Render { cache: None, .. }),
                "outer scissor layer scoping {mode:?} child must render offscreen, got {:?}",
                planner.dispositions[0],
            );
            assert!(
                matches!(planner.dispositions[1], Disposition::Render { cache: None, .. }),
                "{mode:?} child must render offscreen, got {:?}",
                planner.dispositions[1],
            );
        }

        // 3. Hidden or empty non-normal child does NOT force outer layer to isolate.
        let mut hidden_child =
            plain_scissor_layer(2, 4, Some(0), inner_bounds, NO_CLIP, BlendMode::SrcIn, false);
        hidden_child.planned = Planned::Hidden;
        let hidden_plan = [
            plain_scissor_layer(0, 5, None, outer_bounds, outer_bounds, BlendMode::Normal, false),
            hidden_child,
        ];
        planner.decide(&hidden_plan, &pools2, 64 << 20, true, 4096, 8192);
        assert_eq!(planner.dispositions, vec![Disposition::Inline, Disposition::Skip]);

        // 4. Grandparent (Normal) -> middle (Normal) -> child (SrcIn): middle isolates the SrcIn
        //    child while grandparent composites middle with SourceOver and stays Disposition::Inline.
        let nested_plan = [
            plain_scissor_layer(0, 7, None, outer_bounds, outer_bounds, BlendMode::Normal, false),
            plain_scissor_layer(1, 6, Some(0), outer_bounds, outer_bounds, BlendMode::Normal, false),
            plain_scissor_layer(3, 5, Some(1), inner_bounds, NO_CLIP, BlendMode::SrcIn, false),
        ];
        let slots3: [Option<TestTarget>; 3] = [None, None, None];
        let pools3 = Pools { slots: &slots3, retained: &[], spare: &[], bpp: 4 };
        planner.decide(&nested_plan, &pools3, 64 << 20, true, 4096, 8192);
        assert_eq!(planner.dispositions[0], Disposition::Inline);
        assert!(matches!(planner.dispositions[1], Disposition::Render { cache: None, .. }));
        assert!(matches!(planner.dispositions[2], Disposition::Render { cache: None, .. }));

        // 5. Explicit `isolated: true` isolates an integer-aligned layer even with Normal children.
        let explicit_plan = [
            plain_scissor_layer(0, 3, None, outer_bounds, outer_bounds, BlendMode::Normal, true),
        ];
        let slots1: [Option<TestTarget>; 1] = [None];
        let pools1 = Pools { slots: &slots1, retained: &[], spare: &[], bpp: 4 };
        planner.decide(&explicit_plan, &pools1, 64 << 20, true, 4096, 8192);
        assert!(matches!(planner.dispositions[0], Disposition::Render { cache: None, .. }));
    }

    #[test]
    fn oversized_isolation_layer_clamps_to_vis_or_skips_porter_duff_children() {
        use rune_core::BlendMode;

        let mut planner = Planner::default();
        let child_bounds = [100.0, 100.0, 400.0, 180.0];

        // 1. Oversized container edges (10000x400 > max_target=4096) whose visible rect (400x200)
        //    fits within max_target: clamps to `vis` and stays isolated so SrcIn/SrcAtop still work.
        for mode in [BlendMode::SrcIn, BlendMode::SrcAtop] {
            let mut parent = plain_scissor_layer(
                0,
                5,
                None,
                [0.0, 0.0, 10_000.0, 400.0],
                NO_CLIP,
                BlendMode::Normal,
                false,
            );
            parent.vis = [0.0, 0.0, 400.0, 200.0];
            let child = plain_scissor_layer(2, 4, Some(0), child_bounds, NO_CLIP, mode, false);
            let plan = [parent, child];
            let slots2: [Option<TestTarget>; 2] = [None, None];
            let pools2 = Pools { slots: &slots2, retained: &[], spare: &[], bpp: 4 };
            planner.decide(&plan, &pools2, 64 << 20, true, 4096, 4096);
            assert_eq!(
                planner.dispositions[0],
                Disposition::Render { rect: [0.0, 0.0, 400.0, 200.0], cache: None },
                "oversized parent with fitting vis must clamp to vis and stay isolated for {mode:?}",
            );
            assert!(
                matches!(planner.dispositions[1], Disposition::Render { cache: None, .. }),
                "{mode:?} child inside clamped isolated parent must still render",
            );
        }

        // 2. Truly oversized container (both edges and vis = 10000x400 > max_target=4096):
        //    parent falls back to Inline, normal child still inlines, and SrcIn/SrcAtop child is
        //    skipped rather than compositing against an unisolated opaque backdrop.
        for mode in [BlendMode::SrcIn, BlendMode::SrcAtop] {
            let parent = plain_scissor_layer(
                0,
                7,
                None,
                [0.0, 0.0, 10_000.0, 400.0],
                NO_CLIP,
                BlendMode::Normal,
                false,
            );
            let normal_child =
                plain_scissor_layer(1, 3, Some(0), child_bounds, NO_CLIP, BlendMode::Normal, false);
            let blend_child =
                plain_scissor_layer(4, 6, Some(0), child_bounds, NO_CLIP, mode, false);
            let plan = [parent, normal_child, blend_child];
            let slots3: [Option<TestTarget>; 3] = [None, None, None];
            let pools3 = Pools { slots: &slots3, retained: &[], spare: &[], bpp: 4 };
            planner.decide(&plan, &pools3, 64 << 20, true, 4096, 4096);
            assert_eq!(planner.dispositions[0], Disposition::Inline);
            assert_eq!(planner.dispositions[1], Disposition::Inline);
            assert_eq!(
                planner.dispositions[2],
                Disposition::Skip,
                "{mode:?} child must be skipped when parent overflows max_target to Inline",
            );
        }
    }
}
