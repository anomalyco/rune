//! 64-instance block summary index and per-thread pooled scratch storage for
//! [`SubtreeCapture::shifted_tile`] and [`SubtreeTileCuller::shifted_tile`].

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};

use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};

use super::super::{CaptureTile, SubtreeCapture};
use super::{TILE_CULL_PAD, all_finite_4, intersect_clip_padded, shifted_tile_with};
use crate::{Instance, Kind, rects_overlap, unpack_kind_spatial};

/// Number of consecutive instances summarized per [`BlockSummary`] entry.
pub(super) const CULL_BLOCK_SIZE: usize = 64;

/// Maximum retained element capacity for pooled `kept_old` index-remap scratch (`32 KiB`).
const MAX_KEPT_CAP: usize = 8192;

/// Maximum retained element capacity for pooled `ScopeFrame` stack scratch.
const MAX_STACK_CAP: usize = 64;

#[derive(Clone, Copy)]
pub(super) enum ScopeMode {
    /// Active region `[x0, y0, x1, y1]` in original capture coordinates (finite, non-empty) whose
    /// pixels can influence the output tile through enclosing layers.
    Cull([f32; 4]),
    /// Fail-closed: preserve every instance inside the enclosing layer scope.
    KeepAll,
}

#[derive(Clone, Copy)]
pub(super) struct ScopeFrame {
    pub(super) mode: ScopeMode,
    pub(super) open_out_idx: usize,
    pub(super) can_elide_empty: bool,
}

#[derive(Clone, Copy)]
pub(super) struct SidecarOrder {
    pub(super) masks_sorted: bool,
    pub(super) motion_blurs_sorted: bool,
    pub(super) scroll_fade_blurs_sorted: bool,
    pub(super) drop_shadows_sorted: bool,
}

#[inline]
pub(super) fn sidecar_meta<S>(capture: &SubtreeCapture<S>) -> (bool, SidecarOrder) {
    let has_sidecars = !(capture.element_shaders.is_empty()
        && capture.layer_masks.is_empty()
        && capture.layer_motion_blurs.is_empty()
        && capture.layer_scroll_fade_blurs.is_empty()
        && capture.layer_drop_shadows.is_empty()
        && capture.layer_render_effects.is_empty()
        && capture.backdrop_filters.is_empty()
        && capture.effect_backdrops.is_empty());
    let order = if has_sidecars {
        SidecarOrder {
            masks_sorted: capture.layer_masks.is_sorted_by_key(|d| d.layer_instance),
            motion_blurs_sorted: capture
                .layer_motion_blurs
                .is_sorted_by_key(|d| d.layer_instance),
            scroll_fade_blurs_sorted: capture
                .layer_scroll_fade_blurs
                .is_sorted_by_key(|d| d.layer_instance),
            drop_shadows_sorted: capture
                .layer_drop_shadows
                .is_sorted_by_key(|d| d.layer_instance),
        }
    } else {
        SidecarOrder {
            masks_sorted: true,
            motion_blurs_sorted: true,
            scroll_fade_blurs_sorted: true,
            drop_shadows_sorted: true,
        }
    };
    (has_sidecars, order)
}

/// Conservative per-instance cull classification shared by `should_keep_instance` and
/// [`BlockSummary`] construction.
#[derive(Clone, Copy)]
pub(super) enum InstanceCullBounds {
    /// Scope marker or fail-closed instance; cannot be skipped by a block AABB.
    KeepAll,
    /// Plain instance clipped to empty by its own finite, closed `clip` edges.
    Empty,
    /// Finite conservative bounds `[x0, y0, x1, y1]` padded by [`TILE_CULL_PAD`] and tightened by
    /// finite closed `clip` edges, tested with [`rects_overlap`].
    Bounds([f32; 4]),
}

#[inline]
pub(super) fn instance_cull_bounds(
    inst: &Instance,
    kind: Option<Kind>,
    spatial_id: u16,
) -> InstanceCullBounds {
    if spatial_id != 0 {
        return InstanceCullBounds::KeepAll;
    }
    match kind {
        None | Some(Kind::Effect | Kind::BackdropBlur | Kind::Layer | Kind::LayerEnd) => {
            return InstanceCullBounds::KeepAll;
        }
        Some(Kind::Glyph) if inst.params[0] != 0.0 => return InstanceCullBounds::KeepAll,
        _ => {}
    }
    let r = inst.rect;
    if !all_finite_4(r) || r[2] < 0.0 || r[3] < 0.0 || inst.clip.iter().any(|v| v.is_nan()) {
        return InstanceCullBounds::KeepAll;
    }
    let Some((x0, y0, x1, y1)) = inst.damage_quad_bounds() else {
        return InstanceCullBounds::KeepAll;
    };
    if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite())
        || x1 < x0
        || y1 < y0
    {
        return InstanceCullBounds::KeepAll;
    }
    let padded = [
        x0 - TILE_CULL_PAD,
        y0 - TILE_CULL_PAD,
        x1 + TILE_CULL_PAD,
        y1 + TILE_CULL_PAD,
    ];
    if !all_finite_4(padded) {
        return InstanceCullBounds::KeepAll;
    }
    match intersect_clip_padded(padded, inst.clip) {
        Some(clipped) => InstanceCullBounds::Bounds(clipped),
        None => InstanceCullBounds::Empty,
    }
}

/// Conservative summary of one contiguous `1..=64` instance block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum BlockSummary {
    /// Every instance in the block is a non-scope, non-fail-closed primitive clipped to empty.
    Empty,
    /// Every instance in the block is a non-scope, non-fail-closed primitive whose cull bounds are
    /// enclosed by finite `union_aabb` (`[x0, y0, x1, y1]`).
    Plain { union_aabb: [f32; 4] },
    /// Contains at least one `Layer`/`LayerEnd` marker or fail-closed instance.
    HasScopeOrKeepAll,
}

impl BlockSummary {
    /// Returns `true` when the entire block produces no kept instances and leaves `skip_depth` and
    /// the scope stack unchanged. `Plain` blocks skip only when `skip_depth == 0` and `cull_rect`
    /// is finite (so partial-`NaN` or non-finite rects fail closed to `false`) and disjoint under
    /// [`rects_overlap`].
    #[inline]
    pub(super) fn can_skip(self, skip_depth: usize, active_mode: ScopeMode) -> bool {
        match self {
            Self::HasScopeOrKeepAll => false,
            Self::Empty => skip_depth > 0 || matches!(active_mode, ScopeMode::Cull(_)),
            Self::Plain { union_aabb } => {
                skip_depth == 0
                    && matches!(
                        active_mode,
                        ScopeMode::Cull(cull_rect)
                            if all_finite_4(cull_rect) && !rects_overlap(union_aabb, cull_rect)
                    )
            }
        }
    }
}

fn summarize_block(chunk: &[Instance]) -> BlockSummary {
    let mut union: Option<[f32; 4]> = None;
    for inst in chunk {
        let (kind, spatial_id) = unpack_kind_spatial(inst.params[1]);
        match instance_cull_bounds(inst, kind, spatial_id) {
            InstanceCullBounds::KeepAll => return BlockSummary::HasScopeOrKeepAll,
            InstanceCullBounds::Empty => {}
            InstanceCullBounds::Bounds(b) => {
                union = Some(match union {
                    Some(u) => [u[0].min(b[0]), u[1].min(b[1]), u[2].max(b[2]), u[3].max(b[3])],
                    None => b,
                });
            }
        }
    }
    match union {
        Some(union_aabb) => BlockSummary::Plain { union_aabb },
        None => BlockSummary::Empty,
    }
}

/// Reusable per-capture culling index for repeated tiled readbacks via
/// [`SubtreeTileCuller::shifted_tile`].
///
/// Precomputes sidecar sort order and conservative 64-instance block summaries once so repeated
/// tile queries skip disjoint plain blocks in one AABB check while matching
/// [`SubtreeCapture::shifted_tile`] instance-for-instance.
#[doc(hidden)]
pub struct SubtreeTileCuller<'a, S = ()> {
    capture: &'a SubtreeCapture<S>,
    has_sidecars: bool,
    order: SidecarOrder,
    blocks: Vec<BlockSummary>,
}

impl<'a, S> SubtreeTileCuller<'a, S> {
    pub(super) fn new(capture: &'a SubtreeCapture<S>) -> Self {
        let (has_sidecars, order) = sidecar_meta(capture);
        let blocks = if capture.instances.is_empty()
            || u32::try_from(capture.instances.len()).is_err()
        {
            Vec::new()
        } else {
            capture
                .instances
                .chunks(CULL_BLOCK_SIZE)
                .map(summarize_block)
                .collect()
        };
        Self {
            capture,
            has_sidecars,
            order,
            blocks,
        }
    }

    #[cfg(test)]
    fn blocks(&self) -> &[BlockSummary] {
        &self.blocks
    }
}

impl<S: Clone> SubtreeTileCuller<'_, S> {
    /// Returns a cloned capture shifted so device-pixel sub-rectangle `(x, y, width, height)` maps
    /// to `(0, 0, width, height)`, reusing this index's sidecar order and 64-instance block
    /// summaries.
    #[doc(hidden)]
    pub fn shifted_tile(&self, x: u32, y: u32, width: u32, height: u32) -> SubtreeCapture<S> {
        shifted_tile_with(
            self.capture,
            CaptureTile {
                x,
                y,
                width,
                height,
            },
            Some((self.has_sidecars, self.order, &self.blocks)),
        )
    }
}

pub(super) struct CullOut<'s> {
    pub(super) instances: Vec<Instance>,
    pub(super) kept_old: &'s mut Vec<u32>,
    pub(super) init_cap: usize,
    pub(super) track_old: bool,
    pub(super) dx: f32,
    pub(super) dy: f32,
    pub(super) shifted: bool,
}

impl CullOut<'_> {
    #[inline]
    pub(super) fn push(&mut self, old_idx: usize, mut inst: Instance) {
        if self.instances.capacity() == 0 {
            self.instances.reserve(self.init_cap);
            if self.track_old {
                self.kept_old.reserve(self.init_cap);
            }
        }
        if self.shifted {
            inst.translate(self.dx, self.dy);
        }
        self.instances.push(inst);
        if self.track_old {
            self.kept_old.push(old_idx as u32);
        }
    }

    #[inline]
    pub(super) fn truncate(&mut self, len: usize) {
        self.instances.truncate(len);
        if self.track_old {
            self.kept_old.truncate(len);
        }
    }
}

#[derive(Default)]
pub(super) struct CullScratch {
    pub(super) kept_old: Vec<u32>,
    pub(super) stack: Vec<ScopeFrame>,
}

rune_core::tls::thread_local! {
    static CULL_SCRATCH: RefCell<Option<CullScratch>> = const { RefCell::new(None) };
    static CULL_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static CULL_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn release_cull_scratch() {
    CULL_REST_EPOCH
        .try_with(|epoch| epoch.set(epoch.get().wrapping_add(1)))
        .ok();
    let evicted = CULL_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten();
    drop(evicted);
}

#[cold]
#[inline(never)]
fn register_hooks() {
    register_thread_trim_hook(release_cull_scratch);
    register_thread_rest_hook(release_cull_scratch);
}

#[inline]
fn clear_and_cap_vec<T>(vec: &mut Vec<T>, max_cap: usize) {
    vec.clear();
    if vec.capacity() > max_cap {
        vec.shrink_to(max_cap);
    }
}

struct CullScratchGuard {
    scratch: CullScratch,
    rest_epoch: u64,
}

impl Drop for CullScratchGuard {
    fn drop(&mut self) {
        let stale_epoch = self.rest_epoch.wrapping_add(1);
        if CULL_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) != self.rest_epoch {
            return;
        }
        let mut scratch = std::mem::take(&mut self.scratch);
        clear_and_cap_vec(&mut scratch.kept_old, MAX_KEPT_CAP);
        clear_and_cap_vec(&mut scratch.stack, MAX_STACK_CAP);
        let mut incoming = Some(scratch);
        let evicted = CULL_SCRATCH
            .try_with(|cell| {
                let mut slot = cell.try_borrow_mut().ok()?;
                if CULL_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) != self.rest_epoch {
                    return None;
                }
                let item = incoming.take()?;
                slot.replace(item)
            })
            .ok()
            .flatten();
        drop(evicted);
        drop(incoming);
    }
}

/// Runs `f` with a freshly cleared [`CullScratch`] taken from this thread's pool, or a fresh
/// fallback when entered re-entrantly or during TLS teardown.
pub(super) fn with_cull_scratch<R>(f: impl FnOnce(&mut CullScratch) -> R) -> R {
    if !CULL_HOOKS_REGISTERED
        .try_with(|flag| flag.replace(true))
        .unwrap_or(true)
    {
        register_hooks();
    }
    let rest_epoch = CULL_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
    let scratch = CULL_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten()
        .unwrap_or_default();
    let mut guard = CullScratchGuard {
        scratch,
        rest_epoch,
    };
    let out = f(&mut guard.scratch);
    drop(guard);
    out
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CullScratchStats {
    kept_len: usize,
    kept_cap: usize,
    stack_len: usize,
    stack_cap: usize,
}

#[cfg(test)]
fn pooled_stats() -> Option<CullScratchStats> {
    CULL_SCRATCH
        .try_with(|cell| {
            let slot = cell.borrow();
            let p = slot.as_ref()?;
            Some(CullScratchStats {
                kept_len: p.kept_old.len(),
                kept_cap: p.kept_old.capacity(),
                stack_len: p.stack.len(),
                stack_cap: p.stack.capacity(),
            })
        })
        .ok()
        .flatten()
}

#[cfg(test)]
fn rest_epoch() -> u64 {
    CULL_REST_EPOCH.try_with(Cell::get).unwrap_or(0)
}

#[cfg(test)]
#[path = "index_tests.rs"]
mod index_tests;
