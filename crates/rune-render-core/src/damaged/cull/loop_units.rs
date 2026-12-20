//! In-place patching of cached units for loop-stepped frames.

use super::bounds::{collapsed_layer_scope_bounds, collapsed_layer_scope_bounds_with_spatial, is_plain_inline_layer};
use super::spatial::has_active_spatial;
use super::{Instance, Kind, Units, rect_union, unit_bounds, units, units_into};
use crate::SpatialNode;

#[inline]
pub(in crate::damaged) fn is_layer_marker(inst: &Instance) -> bool {
    matches!(inst.kind(), Some(Kind::Layer | Kind::LayerEnd))
}

/// Whether `a` and `b` differ in any field that can change `units` bounds or inline/collapsed
/// layer topology (`rect`, `clip`, `params`, `uv`, or for `Kind::Layer`, transform fields
/// `border` and `fill[..3]`, or a plain-inline classification flip such as `opacity` crossing
/// `1.0` or `fade`/`radii[3]` changing, while keeping strictly non-inline `fill[3]` opacity-only
/// cycles on the geometry-unchanged fast path).
#[inline]
pub fn loop_instance_geom_changed(a: &Instance, b: &Instance) -> bool {
    if a.rect != b.rect || a.clip != b.clip || a.params != b.params || a.uv != b.uv {
        return true;
    }
    (a.kind() == Some(Kind::Layer) || b.kind() == Some(Kind::Layer))
        && (a.border != b.border
            || a.fill[..3] != b.fill[..3]
            || is_plain_inline_layer(a) != is_plain_inline_layer(b))
}

pub(super) fn layer_scope_bounds_with_spatial(
    instances: &[Instance],
    start: usize,
    end: usize,
    w: i32,
    h: i32,
    spatial_nodes: &[SpatialNode],
    clip_ancestors: bool,
) -> [i32; 4] {
    if let Some((matched_end, b)) =
        collapsed_layer_scope_bounds_with_spatial(instances, start, w, h, spatial_nodes, clip_ancestors)
        && matched_end == end
    {
        return b;
    }
    if has_active_spatial(spatial_nodes) {
        return if w > 0 && h > 0 { [0, 0, w, h] } else { [0; 4] };
    }
    let mut b = [0; 4];
    for inst in &instances[start..end] {
        if inst.kind() != Some(Kind::LayerEnd) { b = rect_union(b, unit_bounds(inst, w, h)); }
    }
    b
}

fn layer_scope_bounds_checked(instances: &[Instance], start: usize, end: usize, w: i32, h: i32) -> Option<[i32; 4]> {
    if end > instances.len() || end.saturating_sub(start) < 2 {
        return None;
    }
    let (matched_end, b) = collapsed_layer_scope_bounds(instances, start, w, h)?;
    (matched_end == end).then_some(b)
}

/// Patches cached `units` in place for loop-stepped `patched` instance indices (updating each
/// affected single-instance unit or recomputing its enclosing layer unit's bounds). Returns
/// `false` if any patched slot is (or broke) a `Kind::Layer` / `Kind::LayerEnd` boundary or
/// `units` does not cover `instances.len()`. On `false`, `units` may have been partially
/// mutated and must be discarded and rebuilt via `units(instances, size)` by the caller.
pub fn patch_loop_units(units: &mut Units, instances: &[Instance], patched: &[u32], size: (u32, u32)) -> bool {
    if instances.is_empty() {
        return units.is_empty();
    }
    if units.last().map_or(0, |(r, _)| r.end) as usize != instances.len() {
        return false;
    }
    let ((w, h), mut last_layer_unit) = ((size.0 as i32, size.1 as i32), None);
    for &slot in patched {
        let idx = slot as usize;
        let Some(inst) = instances.get(idx) else { return false };
        if is_layer_marker(inst) {
            return false;
        }
        let u_idx = if units.get(idx).is_some_and(|(r, _)| r.start == slot && r.end == slot + 1) {
            idx
        } else {
            units.partition_point(|(r, _)| r.end <= slot)
        };
        let Some((range, bounds)) = units.get_mut(u_idx) else { return false };
        if !range.contains(&slot) {
            return false;
        }
        if range.end - range.start == 1 {
            *bounds = unit_bounds(inst, w, h);
        } else {
            if slot == range.start || slot + 1 == range.end {
                return false;
            }
            if last_layer_unit != Some(u_idx) {
                let Some(b) = layer_scope_bounds_checked(instances, range.start as usize, range.end as usize, w, h) else {
                    return false;
                };
                *bounds = b;
                last_layer_unit = Some(u_idx);
            }
        }
    }
    true
}

/// Explicit synchronization state of `DamageState::loop_units` relative to `Renderer`'s held
/// instance baseline (`Uploads::baseline`).
///
/// Only `Synced` may be reused or patched in place during `arm_loop`. Any non-`arm_loop` upload
/// (`on_prepare(false)` or `on_prepare` from `Synced`), armed rejection (`recycle`), or abandoned
/// `PendingUpload` transitions to `Recycled` — clearing contents while retaining a uniquely owned
/// `Units` allocation so the next `arm_loop` rebuild fills it via `units_into` with zero heap
/// allocations when uniquely owned with sufficient capacity. Idle rest (`clear_retained`),
/// periodic soft trim (`trim_unused`), and explicit invalidation (`invalidate`) drop the recycled
/// buffer back to `Unsynced` (`0 B`), while `trim_unused` shrinks oversized uniquely owned live
/// `Synced`/`PendingUpload` buffers with 2× hysteresis.
#[derive(Default)]
pub enum LoopUnitsState {
    #[default]
    Unsynced,
    /// Unsynced with `Uploads::baseline`, retaining a cleared `Units` allocation whose capacity is
    /// reused on the next `sync_for_loop` rebuild.
    Recycled(std::sync::Arc<Units>),
    PendingUpload { key: (u64, (u32, u32)), units: std::sync::Arc<Units> },
    Synced { key: (u64, (u32, u32)), units: std::sync::Arc<Units> },
}

impl LoopUnitsState {
    #[inline]
    pub fn is_some(&self) -> bool {
        matches!(self, Self::PendingUpload { .. } | Self::Synced { .. })
    }

    #[inline]
    pub fn is_none(&self) -> bool {
        !self.is_some()
    }

    /// Discards any cached or recycled `Units` allocation, returning to `Unsynced` (`0 B`).
    #[inline]
    pub fn invalidate(&mut self) {
        *self = Self::Unsynced;
    }

    /// Releases a parked `Recycled` allocation back to `Unsynced` (`0 B`) during periodic soft
    /// trim (`DamageState::trim_unused`), and shrinks uniquely owned oversized `PendingUpload` /
    /// `Synced` buffers with 2× hysteresis (floor `1024`) while preserving live entries.
    #[inline]
    pub fn trim_unused(&mut self) {
        match self {
            Self::Recycled(_) => *self = Self::Unsynced,
            Self::PendingUpload { units, .. } | Self::Synced { units, .. } => {
                if let Some(buf) = std::sync::Arc::get_mut(units) {
                    if buf.is_empty() {
                        if buf.capacity() > 0 {
                            *buf = Vec::new();
                        }
                    } else {
                        let target = buf.len().max(1024);
                        if buf.capacity() > target.saturating_mul(2) {
                            buf.shrink_to(target);
                        }
                    }
                }
            }
            Self::Unsynced => {}
        }
    }

    #[inline]
    fn recycle_arc(mut arc: std::sync::Arc<Units>) -> Self {
        match std::sync::Arc::get_mut(&mut arc) {
            Some(buf) if buf.capacity() > 0 => {
                buf.clear();
                Self::Recycled(arc)
            }
            _ => Self::Unsynced,
        }
    }

    /// Invalidates synchronization with `Uploads::baseline` while retaining a uniquely owned
    /// `Units` allocation for reuse on the next `sync_for_loop` rebuild (zero heap allocations
    /// when uniquely owned with sufficient capacity).
    #[inline]
    pub fn recycle(&mut self) {
        *self = match std::mem::take(self) {
            Self::PendingUpload { units, .. } | Self::Synced { units, .. } => {
                Self::recycle_arc(units)
            }
            Self::Recycled(arc) => Self::recycle_arc(arc),
            Self::Unsynced => Self::Unsynced,
        };
    }

    #[inline]
    pub fn heap_bytes(&self) -> usize {
        let cap = match self {
            Self::PendingUpload { units, .. }
            | Self::Synced { units, .. }
            | Self::Recycled(units) => units.capacity(),
            Self::Unsynced => 0,
        };
        cap.saturating_mul(std::mem::size_of::<(std::ops::Range<u32>, [i32; 4])>())
    }

    /// Synchronizes cached units for an `arm_loop` frame and transitions to `PendingUpload` until
    /// `on_prepare` confirms the matching loop patch uploaded into `Uploads::baseline`.
    ///
    /// Reuses any uniquely owned `Units` buffer (from `Recycled`, a mismatched `Synced`, an
    /// abandoned `PendingUpload`, or an unpatchable `Synced` rebuild) via `units_into` so
    /// rebuilding after a non-`arm_loop` frame performs zero heap allocations when uniquely owned
    /// with sufficient capacity.
    pub fn sync_for_loop(
        &mut self,
        key: (u64, (u32, u32)),
        instances: &[Instance],
        patched: &[u32],
        geom_changed: bool,
        held_has_layer: bool,
    ) -> Result<&std::sync::Arc<Units>, &'static str> {
        let prev = std::mem::take(self);
        let rebuild = |reusable: Option<std::sync::Arc<Units>>| {
            if let Some(mut arc) = reusable
                && let Some(buf) = std::sync::Arc::get_mut(&mut arc)
            {
                return match units_into(instances, key.1, buf) {
                    Ok(()) => Ok(arc),
                    Err(e) => Err((e, Some(arc))),
                };
            }
            units(instances, key.1)
                .map(std::sync::Arc::new)
                .map_err(|e| (e, None))
        };
        let next = match prev {
            Self::Synced { key: k, units: mut arc } if k == key => {
                let hit = !geom_changed
                    || (!held_has_layer
                        && std::sync::Arc::get_mut(&mut arc)
                            .is_some_and(|u| patch_loop_units(u, instances, patched, key.1)));
                if hit {
                    Ok(arc)
                } else {
                    rebuild(Some(arc))
                }
            }
            Self::Synced { units: arc, .. }
            | Self::PendingUpload { units: arc, .. }
            | Self::Recycled(arc) => rebuild(Some(arc)),
            Self::Unsynced => rebuild(None),
        };
        match next {
            Ok(arc) => {
                *self = Self::PendingUpload { key, units: arc };
                match self {
                    Self::PendingUpload { units, .. } => Ok(units),
                    Self::Unsynced | Self::Recycled(_) | Self::Synced { .. } => unreachable!(),
                }
            }
            Err((e, recycled)) => {
                *self = recycled.map_or(Self::Unsynced, Self::recycle_arc);
                Err(e)
            }
        }
    }

    /// Advances state after `Renderer::write_instances` updates `Uploads::baseline`.
    /// Promotes `PendingUpload` to `Synced` only when `loop_armed_patch` confirms that the armed
    /// `arm_loop` patch was uploaded; every other upload invalidates synchronization while
    /// retaining a uniquely owned `Units` buffer in `Recycled` for the next `arm_loop` rebuild.
    pub fn on_prepare(&mut self, loop_armed_patch: bool) {
        *self = match (std::mem::take(self), loop_armed_patch) {
            (Self::PendingUpload { key, units }, true) => Self::Synced { key, units },
            (
                Self::PendingUpload { units, .. }
                | Self::Synced { units, .. }
                | Self::Recycled(units),
                _,
            ) => Self::recycle_arc(units),
            (Self::Unsynced, _) => Self::Unsynced,
        };
    }

    /// Retires an un-uploaded `PendingUpload` entry when a frame ends without preparing it
    /// (retaining its uniquely owned `Units` buffer in `Recycled`), while preserving a `Synced`
    /// entry matching `Uploads::baseline`.
    pub fn on_frame_ended(&mut self) {
        if let Self::PendingUpload { .. } = self
            && let Self::PendingUpload { units, .. } = std::mem::take(self)
        {
            *self = Self::recycle_arc(units);
        }
    }
}

#[cfg(test)]
#[path = "loop_units_tests.rs"]
mod tests;
