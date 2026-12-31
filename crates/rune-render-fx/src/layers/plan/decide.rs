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

#[inline]
fn target_mipped(size: [u32; 2], mips: bool) -> bool {
    mips && crate::layer_mip_level_count(size[0], size[1]) > 1
}

#[inline]
fn target_base_bytes(size: [u32; 2], bpp: u64, mipped: bool) -> u64 {
    let levels = if mipped { crate::layer_mip_level_count(size[0], size[1]) } else { 1 };
    crate::mip_chain_bytes(size[0], size[1], levels, 1, bpp)
}

fn size_fits(size: [u32; 2], width: u32, height: u32, bucket: [u32; 2]) -> bool {
    size[0] >= width
        && size[1] >= height
        && (size == bucket
            || u64::from(size[0]) * u64::from(size[1])
                <= u64::from(width.max(BUCKET))
                    .saturating_mul(u64::from(height.max(BUCKET)))
                    .saturating_mul(2))
}

/// Picks the replacement allocation size when an uncached, unmipped slot target `prev` is replaced.
/// Returns the tight 64-pixel `bucket` on shrinks and aspect-ratio flips (one axis shrinking while
/// the other grows). On pure growth (`prev[0] <= bucket[0] && prev[1] <= bucket[1]` with at least
/// one axis larger), scales each overflowing axis to `1.5×` rounded up to `BUCKET`, clamped to
/// `max_target`, the `size_fits` 2× area ceiling (so the next frame keeps it), and `spare_cap`
/// whenever `bucket` itself fits in the spare pool (so headroom never turns a parkable target into
/// an unparkable drop).
fn grow_target_size(
    prev: [u32; 2],
    extent: [u32; 2],
    bucket: [u32; 2],
    max_target: u32,
    spare_cap: u64,
    bpp: u64,
) -> [u32; 2] {
    if prev[0] > bucket[0] || prev[1] > bucket[1] || prev == bucket {
        return bucket;
    }
    let [width, height] = extent;
    let bucket_64 = u64::from(BUCKET);
    let max_area = u64::from(width.max(BUCKET))
        .saturating_mul(u64::from(height.max(BUCKET)))
        .saturating_mul(2);
    let fits_spare = |c: [u32; 2]| {
        bpp > 0
            && u64::from(c[0])
                .saturating_mul(u64::from(c[1]))
                .checked_mul(bpp)
                .is_some_and(|b| b <= spare_cap)
    };
    let keep_parkable = fits_spare(bucket);
    let ok = |c: [u32; 2]| size_fits(c, width, height, bucket) && (!keep_parkable || fits_spare(c));
    let mut cand = bucket;
    for k in 0..2 {
        if prev[k] < bucket[k] {
            let scaled = u64::from(prev[k]).saturating_add(u64::from(prev[k]) / 2);
            let aligned = scaled.div_ceil(bucket_64).saturating_mul(bucket_64);
            let grown = u32::try_from(aligned).unwrap_or(u32::MAX);
            cand[k] = grown.max(bucket[k]).min(max_target);
        }
    }
    if ok(cand) {
        return cand;
    }
    // Single-axis growth can slightly exceed the 2× area ceiling (when the fixed axis was rounded
    // up to a 64 px bucket) or `spare_cap`; clamp that axis down to the largest fitting bucket.
    let gx = prev[0] < bucket[0];
    let gy = prev[1] < bucket[1];
    if gx != gy {
        let k = usize::from(gy);
        let other = u64::from(cand[1 - k]);
        if other > 0 {
            let mut limit = max_area / other;
            if keep_parkable {
                let spare_limit = other.checked_mul(bpp).map_or(0, |row| spare_cap / row);
                limit = limit.min(spare_limit);
            }
            let aligned = (limit / bucket_64) * bucket_64;
            let clamped = u32::try_from(aligned).unwrap_or(u32::MAX);
            cand[k] = clamped.max(bucket[k]).min(max_target);
            if ok(cand) {
                return cand;
            }
        }
    }
    bucket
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
            let (bucket, _, _) = bucket_of(rect);
            if bucket[0] == 0 || bucket[1] == 0 || bucket[0] > max_dim || bucket[1] > max_dim {
                continue;
            }
            let want_mipped = target_mipped(bucket, layer.mips);
            let Some(at) = self.kept.position(pools, |t| t.cache == Some(cache) && t.mipped == want_mipped) else {
                continue;
            };
            let bytes = self.kept.held(at, pools).bytes;
            let over = active.saturating_add(bytes) > budget || active_caches >= max_caches;
            // A cache with contents keeps its place under the budget: it can't be made again cheaply.
            if over && layer.begin + 1 < layer.end {
                continue;
            }
            if !over {
                active = active.saturating_add(bytes);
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
                            | Disposition::InlineErase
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
                super::super::cutout::InlineCutout::Erase
                    if isolate && matches!(parent, Some(Disposition::Render { .. })) =>
                {
                    self.dispositions[index] = Disposition::InlineErase;
                    continue;
                }
                super::super::cutout::InlineCutout::Erase
                | super::super::cutout::InlineCutout::None => {}
            }
            if !isolate {
                // Without isolation (`breaker`), every group draws straight into its parent.
                self.dispositions[index] = Disposition::Inline;
                continue;
            }
            if layer.scroll_fade_blur.is_some() && !layer.blend_mode.reads_backdrop() {
                let mut ancestor_sfb = false;
                let mut p = layer.parent;
                while let Some(pi) = p {
                    if matches!(self.dispositions[pi], Disposition::ScrollFadeBlur { .. }) {
                        ancestor_sfb = true;
                        break;
                    }
                    p = plan[pi].parent;
                }
                if !ancestor_sfb {
                    self.dispositions[index] = Disposition::ScrollFadeBlur { rect };
                    continue;
                }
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
                let want_mipped = target_mipped(bucket, layer.mips);
                let needed = target_base_bytes(bucket, bpp, want_mipped);
                if has_contents
                    && bucket[0] > 0
                    && bucket[1] > 0
                    && bucket[0] <= max_dim
                    && bucket[1] <= max_dim
                    && active.saturating_add(needed) <= budget
                    && active_caches < max_caches
                {
                    active = active.saturating_add(needed);
                    active_caches += 1;
                    cache = Some((node, sig));
                    match previous {
                        // Take the target this node kept when it fits (or when `slots[index]` is
                        // empty/oversized). Defer spare-pool LRU trimming until Pass 3 so parking
                        // an existing slot cannot evict a fitting spare needed later this frame.
                        Some(at) => {
                            let prev = self.kept.held(at, pools);
                            let prev_kept_bytes = if layer.blur == 0.0 && layer.shader.is_none() {
                                target_base_bytes(prev.size, bpp, prev.mipped)
                            } else {
                                prev.bytes
                            };
                            let prev_fits = prev.mipped == want_mipped && size_fits(prev.size, width, height, bucket)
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
                && layer.motion_blur.is_none() && layer.drop_shadow.is_none() && layer.render_effect.is_none()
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
                rune_core::tls::thread_local! {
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
                Disposition::Skip | Disposition::Inline | Disposition::InlineCutout(_) | Disposition::InlineErase | Disposition::ScrollFadeBlur { .. } | Disposition::BlurAtlas { .. } => {
                    if self.park_slot_untrimmed(index, spare_cap, pools) {
                        parked_needs_trim = true;
                    }
                    continue;
                }
                Disposition::Render { rect, cache } => (rect, cache.is_some()),
            };
            let (bucket, width, height) = clamped_bucket_of(bounds, max_target);
            let want_mipped = target_mipped(bucket, layer.mips);
            let reserved_cache_bytes = if is_cached {
                target_base_bytes(bucket, bpp, want_mipped)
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
                    target_base_bytes(t.size, bpp, t.mipped)
                } else {
                    t.bytes
                }
            };
            let fits_cache_budget =
                |t: &super::Held| !is_cached || kept_bytes_of(t) <= max_target_bytes;
            let spare_fits =
                |t: &super::Held| t.mipped == want_mipped && size_fits(t.size, width, height, bucket) && fits_cache_budget(t);
            // An exact-bucket blurred/shaded target cannot be shrunk by `Move::Create` (which
            // allocates the same `bucket` and attaches the same scratch), so accept it as a
            // fallback; when another active cache is already committed (`active_caches > 1`),
            // decline cache retention on this layer so `active` never exceeds `budget`.
            let exact_bucket_fallback = |t: &super::Held| {
                is_cached && t.mipped == want_mipped && t.size == bucket && kept_bytes_of(t) > max_target_bytes
            };
            let mut spare_missed = false;
            let mut prev_size: Option<[u32; 2]> = None;
            while let Some(source) = self.slots[index] {
                let held = pools.held(source);
                if held.mipped == want_mipped && size_fits(held.size, width, height, bucket)
                    && (fits_cache_budget(&held) || exact_bucket_fallback(&held))
                {
                    if is_cached {
                        let extra = kept_bytes_of(&held).saturating_sub(reserved_cache_bytes);
                        if extra > budget.saturating_sub(active) && active_caches > 1 {
                            if let Disposition::Render { cache, .. } = &mut self.dispositions[index]
                            {
                                *cache = None;
                            }
                            active = active.saturating_sub(reserved_cache_bytes);
                            active_caches -= 1;
                        } else if extra > 0 {
                            active = active.saturating_add(extra);
                            self.trim(active, active_caches, budget, max_caches, pools);
                        }
                    }
                    break;
                }
                if let Some(later) = self.later_taker(index, held.size, held.mipped, max_target, plan, pools) {
                    self.slots.swap(index, later);
                    self.moves.push(Move::Swap(index, later));
                    if plan[later].blur == 0.0 {
                        self.moves.push(Move::Unblur(later));
                    }
                    if plan[later].shader.is_none() {
                        self.moves.push(Move::Unshader(later));
                    }
                } else {
                    if held.mipped == want_mipped {
                        prev_size = Some(held.size);
                    }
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
                                    active = active.saturating_sub(reserved_cache_bytes);
                                    active_caches -= 1;
                                } else if extra > 0 {
                                    active = active.saturating_add(extra);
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
                                active = active.saturating_sub(reserved_cache_bytes);
                                active_caches -= 1;
                            } else if extra > 0 {
                                active = active.saturating_add(extra);
                                self.trim(active, active_caches, budget, max_caches, pools);
                            }
                        }
                    }
                    None => {
                        if parked_needs_trim {
                            self.trim_parked(spare_cap, max_spare_targets, pools);
                            parked_needs_trim = false;
                        }
                        let create_size = match prev_size {
                            Some(prev) if !is_cached && !want_mipped => grow_target_size(
                                prev,
                                [width, height],
                                bucket,
                                max_target,
                                spare_cap,
                                bpp,
                            ),
                            _ => bucket,
                        };
                        self.slots[index] = Some(if want_mipped {
                            Source::NewMipped(create_size)
                        } else {
                            Source::New(create_size)
                        });
                        self.moves.push(Move::Create {
                            slot: index,
                            size: create_size,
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
        want_mipped: bool,
        pools: &Pools<'_, T>,
    ) -> bool {
        self.slots[index].is_some_and(|source| {
            let held = pools.held(source);
            held.mipped == want_mipped && size_fits(held.size, width, height, bucket)
        })
    }

    /// The first later layer in this frame that renders offscreen, does not already hold a fitting
    /// target, and can use one of `size`.
    fn later_taker<T: Describe>(
        &self,
        after: usize,
        size: [u32; 2],
        mipped: bool,
        max_target: u32,
        plan: &[Layer],
        pools: &Pools<'_, T>,
    ) -> Option<usize> {
        ((after + 1)..self.dispositions.len()).find(|&later| {
            let Disposition::Render { rect, .. } = self.dispositions[later] else {
                return false;
            };
            let (bucket, width, height) = clamped_bucket_of(rect, max_target);
            let later_mipped = target_mipped(bucket, plan[later].mips);
            later_mipped == mipped
                && !self.slot_fits(later, width, height, bucket, later_mipped, pools)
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
            let dropped = self.parked.held(oldest, pools).bytes;
            self.parked.swap_remove(oldest);
            self.moves.push(Move::Drop(Kept::Spare(oldest)));
            bytes = if bytes == u64::MAX {
                self.parked.bytes(pools)
            } else {
                bytes.saturating_sub(dropped)
            };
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
            let dropped = self.kept.held(oldest, pools).bytes;
            self.kept.swap_remove(oldest);
            self.moves.push(Move::Drop(Kept::Retained(oldest)));
            bytes = if bytes == u64::MAX {
                self.kept.bytes(pools)
            } else {
                bytes.saturating_sub(dropped)
            };
        }
    }
}

#[cfg(test)]
#[path = "decide_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "grow_tests.rs"]
mod grow_tests;
