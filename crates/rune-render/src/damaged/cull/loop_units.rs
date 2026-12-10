//! In-place patching of cached units for loop-stepped frames.

use super::{Instance, Kind, Units, effect_pixel_bounds, rect_union, unit_bounds, units};

#[inline]
pub(in crate::damaged) fn is_layer_marker(inst: &Instance) -> bool {
    matches!(inst.kind(), Some(Kind::Layer | Kind::LayerEnd))
}

/// Whether `a` and `b` differ in any field that can change `units` bounds (`rect`, `clip`,
/// `params`, `uv`, or for `Kind::Layer`, transform fields `border` and `fill[..3]`, while keeping
/// `fill[3]` opacity-only cycles on the geometry-unchanged fast path).
#[inline]
pub fn loop_instance_geom_changed(a: &Instance, b: &Instance) -> bool {
    if a.rect != b.rect || a.clip != b.clip || a.params != b.params || a.uv != b.uv {
        return true;
    }
    (a.kind() == Some(Kind::Layer) || b.kind() == Some(Kind::Layer))
        && (a.border != b.border || a.fill[..3] != b.fill[..3])
}

pub(super) fn layer_scope_bounds(instances: &[Instance], start: usize, end: usize, w: i32, h: i32) -> [i32; 4] {
    let mut b = [0; 4];
    for inst in &instances[start..end] {
        if inst.kind() != Some(Kind::LayerEnd) { b = rect_union(b, unit_bounds(inst, w, h)); }
    }
    b
}

fn layer_scope_bounds_checked(instances: &[Instance], start: usize, end: usize, w: i32, h: i32) -> Option<[i32; 4]> {
    let first = instances.get(start)?;
    if first.kind() != Some(Kind::Layer) || end > instances.len() || end - start < 2 { return None; }
    let (mut b, mut depth) = (first.pixel_bounds(w, h), 1u32);
    for inst in &instances[start + 1..end] {
        if depth == 0 { return None; }
        match inst.kind() {
            Some(Kind::Layer) => { depth += 1; b = rect_union(b, inst.pixel_bounds(w, h)); }
            Some(Kind::LayerEnd) => depth -= 1,
            Some(Kind::Effect | Kind::BackdropBlur) => b = rect_union(b, effect_pixel_bounds(inst, w, h)),
            _ => b = rect_union(b, inst.pixel_bounds(w, h)),
        }
    }
    (depth == 0).then_some(b)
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
/// Only `Synced` may be reused or patched in place during `arm_loop`; any non-`arm_loop`
/// upload (`on_prepare(false)` or `on_prepare` from `Synced`), disarm, armed rejection, or
/// abandoned `PendingUpload` transitions back to `Unsynced` so a bypassed frame can never leave
/// stale unit bounds for an untouched slot on a later `arm_loop`.
#[derive(Default)]
pub enum LoopUnitsState {
    #[default]
    Unsynced,
    PendingUpload { key: (u64, (u32, u32)), units: std::sync::Arc<Units> },
    Synced { key: (u64, (u32, u32)), units: std::sync::Arc<Units> },
}

impl LoopUnitsState {
    #[inline] pub fn is_some(&self) -> bool { !matches!(self, Self::Unsynced) }
    #[inline] pub fn is_none(&self) -> bool { matches!(self, Self::Unsynced) }
    #[inline] pub fn invalidate(&mut self) { *self = Self::Unsynced; }

    #[inline]
    pub fn heap_bytes(&self) -> usize {
        match self {
            Self::PendingUpload { units, .. } | Self::Synced { units, .. } => {
                units.capacity().saturating_mul(std::mem::size_of::<(std::ops::Range<u32>, [i32; 4])>())
            }
            Self::Unsynced => 0,
        }
    }

    /// Synchronizes cached units for an `arm_loop` frame and transitions to `PendingUpload` until
    /// `on_prepare` confirms the matching loop patch uploaded into `Uploads::baseline`.
    pub fn sync_for_loop(
        &mut self,
        key: (u64, (u32, u32)),
        instances: &[Instance],
        patched: &[u32],
        geom_changed: bool,
        held_has_layer: bool,
    ) -> Result<&std::sync::Arc<Units>, &'static str> {
        let prev = std::mem::take(self);
        let next = match prev {
            Self::Synced { key: k, units: mut arc } if k == key => {
                let hit = !geom_changed
                    || (!held_has_layer
                        && std::sync::Arc::get_mut(&mut arc)
                            .is_some_and(|u| patch_loop_units(u, instances, patched, key.1)));
                if hit {
                    Ok(arc)
                } else {
                    units(instances, key.1).map(std::sync::Arc::new)
                }
            }
            _ => units(instances, key.1).map(std::sync::Arc::new),
        };
        match next {
            Ok(arc) => {
                *self = Self::PendingUpload { key, units: arc };
                match self {
                    Self::PendingUpload { units, .. } => Ok(units),
                    Self::Unsynced | Self::Synced { .. } => unreachable!(),
                }
            }
            Err(e) => {
                *self = Self::Unsynced;
                Err(e)
            }
        }
    }

    /// Advances state after `Renderer::write_instances` updates `Uploads::baseline`.
    /// Promotes `PendingUpload` to `Synced` only when `loop_armed_patch` confirms that the armed
    /// `arm_loop` patch was uploaded; every other upload invalidates to `Unsynced`.
    pub fn on_prepare(&mut self, loop_armed_patch: bool) {
        *self = match (std::mem::take(self), loop_armed_patch) {
            (Self::PendingUpload { key, units }, true) => Self::Synced { key, units },
            _ => Self::Unsynced,
        };
    }

    /// Drops an un-uploaded `PendingUpload` entry when a frame ends without preparing it,
    /// while preserving a `Synced` entry matching `Uploads::baseline`.
    pub fn on_frame_ended(&mut self) {
        if matches!(self, Self::PendingUpload { .. }) {
            *self = Self::Unsynced;
        }
    }
}
