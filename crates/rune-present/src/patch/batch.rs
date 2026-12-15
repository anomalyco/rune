//! [`PatchBatch`]: incremental coalescing builder for [`ScenePatch`]es.

use rune_motion::{Spring, Vec2};
use rune_core::fx::FxHashMap;

use super::{PatchOp, PropSlot, PropertyUpdate, ScenePatch, ScrollCommitMode, StructuralOp};
use crate::types::{DeviceGeneration, RetainedLayerId, SceneGeneration, SurfaceGeneration, sanitize_vec2};

#[inline]
fn is_instant_spring(spring: Option<Spring>) -> bool {
    spring.is_none_or(|s| s == Spring::NONE)
}

/// Incremental builder that coalesces superseded [`PropertyUpdate`]s between structural and phase
/// barriers while preserving strict ordering of every [`StructuralOp`], FLIP/fade-in starts,
/// `PopulatedRange` updates, and composition-pin boundaries.
#[derive(Clone, Debug, Default)]
pub struct PatchBatch {
    pub(super) ops: Vec<PatchOp>,
    pub(super) pending: Vec<Option<PropertyUpdate>>,
    pub(super) index: FxHashMap<(RetainedLayerId, PropSlot), usize>,
    pub(super) coalesced: u64,
}

impl PatchBatch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a non-droppable [`StructuralOp`], flushing pending property updates first.
    ///
    /// When `op` is [`StructuralOp::Remove`], superseded pending properties for that removed layer
    /// in the current segment are discarded because the layer is about to disappear.
    pub fn push_structural(&mut self, op: StructuralOp) {
        if let StructuralOp::Remove { id: removed_id } = op {
            for slot in &mut self.pending {
                if slot.take_if(|p| p.layer_id() == removed_id).is_some() {
                    self.coalesced = self.coalesced.saturating_add(1);
                }
            }
            self.index
                .retain(|&(layer_id, _), _| layer_id != removed_id);
        }
        self.flush_pending();
        self.ops.push(PatchOp::Structural(op));
    }

    /// Appends a [`PropertyUpdate`], coalescing with a compatible pending update of the same slot
    /// since the last structural or phase barrier.
    pub fn push_property(&mut self, prop: PropertyUpdate) {
        let layer_id = prop.layer_id();
        let slot = prop.slot();
        let key = (layer_id, slot);

        if let Some(&idx) = self.index.get(&key)
            && let Some(existing) = self.pending.get_mut(idx).and_then(Option::as_mut)
        {
            let merged = match (*existing, prop) {
                (
                    PropertyUpdate::SetTranslation { spring: old_sp, .. },
                    PropertyUpdate::SetTranslation { spring: new_sp, .. },
                )
                | (
                    PropertyUpdate::SetOpacity { spring: old_sp, .. },
                    PropertyUpdate::SetOpacity { spring: new_sp, .. },
                ) if is_instant_spring(old_sp) && !is_instant_spring(new_sp) => {
                    // Preserve an instant FLIP / fade-in origin ahead of a spring animation.
                    None
                }
                (
                    PropertyUpdate::ScrollDelta { id, delta: a },
                    PropertyUpdate::ScrollDelta { delta: b, .. },
                ) => {
                    let (sa, sb) = (sanitize_vec2(a), sanitize_vec2(b));
                    let delta = Vec2::new(sa.x + sb.x, sa.y + sb.y);
                    Some(PropertyUpdate::ScrollDelta { id, delta })
                }
                (
                    PropertyUpdate::SetOpacity {
                        force_isolated: old_iso,
                        ..
                    },
                    PropertyUpdate::SetOpacity {
                        id,
                        target,
                        spring,
                        force_isolated: new_iso,
                    },
                ) => Some(PropertyUpdate::SetOpacity {
                    id,
                    target,
                    spring,
                    force_isolated: new_iso.or(old_iso),
                }),
                (
                    PropertyUpdate::ScrollCommit {
                        correction: old, ..
                    },
                    PropertyUpdate::ScrollCommit {
                        correction: new, ..
                    },
                ) => {
                    // Coalesce within one reconcile epoch; keep authoritative jumps ordered.
                    let same = old.mode == ScrollCommitMode::Reconcile
                        && new.mode == ScrollCommitMode::Reconcile
                        && old.scroll_epoch == new.scroll_epoch;
                    same.then_some(if new.acked_seq >= old.acked_seq {
                        prop
                    } else {
                        *existing
                    })
                }
                _ => Some(prop),
            };
            if let Some(merged) = merged {
                *existing = merged;
                self.coalesced = self.coalesced.saturating_add(1);
                return;
            }
        }

        self.clear_barrier_slots(layer_id, slot);
        let idx = self.pending.len();
        self.pending.push(Some(prop));
        self.index.insert(key, idx);
    }

    fn clear_barrier_slots(&mut self, layer_id: RetainedLayerId, slot: PropSlot) {
        use PropSlot::*;
        let barriers: &[PropSlot] = match slot {
            PopulatedRange => &[ScrollDelta, ScrollMotion, ScrollCommit],
            Pinned => &[Translation, ScrollDelta, ScrollMotion, ScrollCommit],
            Translation => &[Pinned],
            ScrollCommit => &[ScrollDelta, ScrollMotion, PopulatedRange, Pinned],
            ScrollDelta => &[ScrollMotion, ScrollCommit, PopulatedRange, Pinned],
            ScrollMotion => &[ScrollDelta, ScrollCommit, PopulatedRange, Pinned],
            Opacity | Clip => &[],
        };
        for &barrier in barriers {
            self.index.remove(&(layer_id, barrier));
        }
    }

    #[inline]
    pub fn coalesced_count(&self) -> u64 {
        self.coalesced
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty() && self.pending.iter().all(Option::is_none)
    }

    fn flush_pending(&mut self) {
        for prop in self.pending.drain(..).flatten() {
            self.ops.push(PatchOp::Property(prop));
        }
        self.index.clear();
    }

    pub(super) fn into_ops(mut self) -> Vec<PatchOp> {
        self.flush_pending();
        self.ops
    }

    /// Seals this batch into a versioned [`ScenePatch`].
    pub fn finish(
        mut self,
        seq: u64,
        scene_gen: SceneGeneration,
        surface_gen: SurfaceGeneration,
        device_gen: DeviceGeneration,
    ) -> ScenePatch {
        self.flush_pending();
        ScenePatch {
            ops: self.ops,
            coalesced_count: self.coalesced,
            ..ScenePatch::new(seq, scene_gen, surface_gen, device_gen)
        }
    }
}
