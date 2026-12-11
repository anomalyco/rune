//! In-place patching of cached units for loop-stepped frames.

use super::{Instance, Kind, Units, effect_pixel_bounds, rect_union, unit_bounds, units, units_into};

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
/// Only `Synced` may be reused or patched in place during `arm_loop`. Any non-`arm_loop` upload
/// (`on_prepare(false)` or `on_prepare` from `Synced`), armed rejection (`recycle`), or abandoned
/// `PendingUpload` transitions to `Recycled` — clearing contents while retaining a uniquely owned
/// `Units` allocation so the next `arm_loop` rebuild fills it via `units_into` with zero
/// reallocation. Idle rest (`clear_retained`), periodic soft trim (`trim_unused`), and explicit
/// invalidation (`invalidate` / `clear`) drop the recycled buffer back to `Unsynced` (`0 B`).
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

    /// Releases any cached or recycled `Units` allocation back to `Unsynced` (`0 B`).
    #[inline]
    pub fn clear(&mut self) {
        *self = Self::Unsynced;
    }

    /// Releases a parked `Recycled` allocation back to `Unsynced` (`0 B`) during periodic soft
    /// trim (`DamageState::trim_unused`), leaving an active `PendingUpload` or `Synced` cache intact.
    #[inline]
    pub fn trim_unused(&mut self) {
        if matches!(self, Self::Recycled(_)) {
            *self = Self::Unsynced;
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
    /// `Units` allocation for zero-allocation reuse on the next `sync_for_loop` rebuild.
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
    /// rebuilding after a non-`arm_loop` frame performs zero heap allocations.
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
        if matches!(self, Self::PendingUpload { .. }) {
            let Self::PendingUpload { units, .. } = std::mem::take(self) else {
                unreachable!();
            };
            *self = Self::recycle_arc(units);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bytemuck::Zeroable;

    use super::*;
    use crate::{KIND_RECT, NO_CLIP};

    fn rect_inst(rect: [f32; 4]) -> Instance {
        Instance {
            rect,
            fill: [0.3, 0.5, 0.7, 1.0],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Zeroable::zeroed()
        }
    }

    #[test]
    fn recycles_units_capacity_across_on_prepare_false_and_sync_for_loop() {
        let size = (1280u32, 720u32);
        let mut insts: Vec<Instance> = (0..256usize)
            .map(|i| rect_inst([(i % 16) as f32 * 40.0, (i / 16) as f32 * 30.0, 20.0, 16.0]))
            .collect();
        let mut state = LoopUnitsState::default();
        assert_eq!(state.heap_bytes(), 0);

        let (vec_ptr, vec_cap, arc_ptr) = {
            let u1 = state
                .sync_for_loop((1, size), &insts, &[0], false, false)
                .expect("initial build");
            assert_eq!(**u1, units(&insts, size).unwrap());
            (u1.as_ptr(), u1.capacity(), Arc::as_ptr(u1))
        };
        let bytes = state.heap_bytes();
        assert!(bytes >= 256 * std::mem::size_of::<(std::ops::Range<u32>, [i32; 4])>());
        state.on_prepare(true);

        // Non-arm_loop upload invalidates sync state while keeping the buffer in `Recycled`.
        insts[10].rect = [500.0, 300.0, 32.0, 24.0];
        state.on_prepare(false);
        assert!(state.is_none());
        assert!(matches!(state, LoopUnitsState::Recycled(_)));
        assert_eq!(state.heap_bytes(), bytes, "recycled capacity stays accounted");

        // Next arm_loop rebuilds with fresh bounds into the exact same buffer and Arc (0 allocs).
        insts[20].rect = [600.0, 320.0, 28.0, 18.0];
        {
            let u2 = state
                .sync_for_loop((2, size), &insts, &[20], true, false)
                .expect("recycled rebuild");
            assert_eq!(**u2, units(&insts, size).unwrap());
            assert_eq!(u2.as_ptr(), vec_ptr, "Units Vec buffer must not reallocate");
            assert_eq!(u2.capacity(), vec_cap);
            assert_eq!(Arc::as_ptr(u2), arc_ptr, "unique Arc wrapper reused");
        }
        state.on_prepare(true);

        // Same-key non-arm_loop upload + subsequent arm_loop also reuses without reallocating.
        insts[30].rect = [700.0, 340.0, 24.0, 20.0];
        state.on_prepare(false);
        let u3 = state
            .sync_for_loop((2, size), &insts, &[20], false, false)
            .expect("second recycled rebuild");
        assert_eq!(**u3, units(&insts, size).unwrap());
        assert_eq!(u3.as_ptr(), vec_ptr);
        assert_eq!(u3.capacity(), vec_cap);
        assert_eq!(Arc::as_ptr(u3), arc_ptr);
    }

    #[test]
    fn recycles_on_rejection_and_frame_end_and_releases_on_trim_clear_and_shared_arc() {
        let size = (640u32, 480u32);
        let insts: Vec<Instance> = (0..128usize)
            .map(|i| rect_inst([(i % 16) as f32 * 30.0, (i / 16) as f32 * 24.0, 16.0, 12.0]))
            .collect();
        let mut state = LoopUnitsState::default();
        let vec_ptr = {
            let u = state.sync_for_loop((1, size), &insts, &[0], false, false).unwrap();
            u.as_ptr()
        };
        let bytes = state.heap_bytes();
        state.on_prepare(true);

        // Rejected arm_loop (`recycle`) invalidates sync state while keeping capacity warm.
        state.recycle();
        assert!(state.is_none());
        assert_eq!(state.heap_bytes(), bytes);
        let u = state.sync_for_loop((1, size), &insts, &[0], false, false).unwrap();
        assert_eq!(u.as_ptr(), vec_ptr);

        // Abandoned `PendingUpload` on frame end also recycles capacity.
        state.on_frame_ended();
        assert!(state.is_none());
        assert_eq!(state.heap_bytes(), bytes);
        let u = state.sync_for_loop((1, size), &insts, &[0], false, false).unwrap();
        assert_eq!(u.as_ptr(), vec_ptr);
        state.on_prepare(true);

        // `trim_unused` preserves active `Synced` state and frees parked `Recycled` to 0 B.
        state.trim_unused();
        assert!(state.is_some());
        assert_eq!(state.heap_bytes(), bytes);
        state.on_prepare(false);
        assert_eq!(state.heap_bytes(), bytes);
        state.trim_unused();
        assert!(matches!(state, LoopUnitsState::Unsynced));
        assert_eq!(state.heap_bytes(), 0);

        // `clear` and `invalidate` drop recycled or live allocations to 0 B.
        let _ = state.sync_for_loop((2, size), &insts, &[0], false, false).unwrap();
        state.on_prepare(false);
        assert!(state.heap_bytes() > 0);
        state.clear();
        assert_eq!(state.heap_bytes(), 0);
        let _ = state.sync_for_loop((3, size), &insts, &[0], false, false).unwrap();
        state.invalidate();
        assert_eq!(state.heap_bytes(), 0);

        // Shared `Arc` is never mutated or recycled while another handle exists.
        let _ = state.sync_for_loop((4, size), &insts, &[0], false, false).unwrap();
        state.on_prepare(true);
        let shared = match &state {
            LoopUnitsState::Synced { units: arc, .. } => Arc::clone(arc),
            _ => panic!("expected Synced"),
        };
        let snapshot = (*shared).clone();
        state.on_prepare(false);
        assert!(matches!(state, LoopUnitsState::Unsynced));
        assert_eq!(state.heap_bytes(), 0);
        assert_eq!(*shared, snapshot);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn damage_state_accounts_recycled_loop_units_and_releases_on_trim_and_clear() {
        let size = (640u32, 480u32);
        let insts: Vec<Instance> = (0..128usize)
            .map(|i| rect_inst([(i % 16) as f32 * 30.0, (i / 16) as f32 * 24.0, 16.0, 12.0]))
            .collect();
        let mut d = crate::damaged::DamageState::default();
        let _ = d.loop_units.sync_for_loop((1, size), &insts, &[0], false, false).unwrap();
        d.loop_units.on_prepare(true);
        d.loop_units.on_prepare(false);
        d.sync_gauge();

        let recycled_bytes = d.loop_units.heap_bytes();
        assert!(recycled_bytes > 0);
        assert_eq!(d.heap_bytes(), recycled_bytes);
        if procwatch::gauges_enabled() {
            assert_eq!(d.gauge_bytes(), recycled_bytes);
        }

        // Periodic soft trim drops recycled buffer to 0 B and syncs `rune.render.damage`.
        d.trim_unused();
        assert_eq!(d.loop_units.heap_bytes(), 0);
        assert_eq!(d.heap_bytes(), 0);
        if procwatch::gauges_enabled() {
            assert_eq!(d.gauge_bytes(), 0);
        }

        // `clear_retained` (idle rest) also releases recycled loop units to 0 B.
        let _ = d.loop_units.sync_for_loop((2, size), &insts, &[0], false, false).unwrap();
        d.loop_units.on_prepare(false);
        d.sync_gauge();
        assert!(d.heap_bytes() > 0);
        drop(d.clear_retained());
        assert_eq!(d.loop_units.heap_bytes(), 0);
        assert_eq!(d.heap_bytes(), 0);
        if procwatch::gauges_enabled() {
            assert_eq!(d.gauge_bytes(), 0);
        }
    }
}
