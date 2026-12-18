//! Versioned scene transaction protocol: ordered non-droppable [`StructuralOp`] deltas,
//! coalesceable [`PropertyUpdate`]s, [`PatchBatch`] coalescing across structural and phase
//! barriers, and full [`SceneSnapshot`] recovery payloads.

use std::sync::Arc;

use rune_motion::{Decay, Spring, Vec2};

use super::geom::{PopulatedRange, PresentRect};
use super::types::{
    DeviceGeneration, FallbackReason, HitRegion, ResourceFence, RetainedLayerDesc, RetainedLayerId,
    SceneGeneration, SurfaceGeneration, TargetGeneration,
};

mod batch;
mod scroll;

pub use batch::PatchBatch;
pub use scroll::{ScrollCommitCorrection, ScrollCommitMode, ScrollReport};

/// Ordered structural scene delta.
///
/// Structural operations may NEVER be dropped or reordered relative to one another. If the bounded
/// presenter channel overflows while holding structural ops, the presenter transitions to
/// [`crate::PresentState::NeedsSnapshot`] and requests an authoritative [`SceneSnapshot`].
#[derive(Clone, Debug, PartialEq)]
pub enum StructuralOp {
    /// Insert or replace a retained layer (`index = None` appends front-most in painter order).
    /// Replacing an existing layer with an unsupported Phase 1 trait removes the stale retained
    /// layer so it cannot double-draw beside the fallback path.
    Insert {
        layer: Box<RetainedLayerDesc>,
        index: Option<usize>,
    },
    /// Remove an existing retained layer and schedule its old ink rect for damage clearing.
    Remove { id: RetainedLayerId },
    /// Move an existing retained layer to `new_index` in back-to-front painter order.
    Reorder {
        id: RetainedLayerId,
        new_index: usize,
    },
    /// Replace a layer's hit-test regions (preserving or updating its layer generation).
    ReplaceHitRegions {
        id: RetainedLayerId,
        generation: TargetGeneration,
        hit_regions: Arc<[HitRegion]>,
    },
    /// Replace a layer's referenced resource lifetime fences and mark its content dirty.
    UpdateResourceFences {
        id: RetainedLayerId,
        fences: Arc<[ResourceFence]>,
    },
    /// Mark a retained layer's drawn pixels dirty in place (optionally updating `content_id`).
    MarkContentDirty {
        id: RetainedLayerId,
        content_id: Option<u64>,
    },
    /// Update a layer's base layout box and rectangular clip in place without resetting live
    /// translation/opacity springs or scroll offset (re-clamping scroll to the new viewport size).
    UpdateBounds {
        id: RetainedLayerId,
        local_bounds: PresentRect,
        clip_rect: PresentRect,
    },
    /// Update the window viewport rectangle and display DPI scale.
    SetViewport {
        viewport: PresentRect,
        dpi_scale: f32,
    },
}

impl StructuralOp {
    /// Convenience constructor boxing `layer` so [`StructuralOp`] stays compact.
    pub fn insert(layer: RetainedLayerDesc, index: Option<usize>) -> Self {
        Self::Insert {
            layer: Box::new(layer),
            index,
        }
    }
}

/// Property update eligible for coalescing within a single structural epoch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PropertyUpdate {
    SetTranslation {
        id: RetainedLayerId,
        target: Vec2,
        spring: Option<Spring>,
    },
    SetOpacity {
        id: RetainedLayerId,
        target: f32,
        spring: Option<Spring>,
        force_isolated: Option<bool>,
    },
    SetClip {
        id: RetainedLayerId,
        clip_rect: PresentRect,
    },
    SetPopulatedRange {
        id: RetainedLayerId,
        populated: PopulatedRange,
    },
    SetPinnedForComposition {
        id: RetainedLayerId,
        pinned: bool,
    },
    /// Additive continuous scroll delta (coalescing sanitizes and sums finite components).
    ScrollDelta {
        id: RetainedLayerId,
        delta: Vec2,
    },
    ScrollImpulse {
        id: RetainedLayerId,
        velocity: Vec2,
        decay: Option<Decay>,
    },
    StopScrollMomentum {
        id: RetainedLayerId,
    },
    ScrollCommit {
        id: RetainedLayerId,
        correction: ScrollCommitCorrection,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum PropSlot {
    Translation,
    Opacity,
    Clip,
    PopulatedRange,
    Pinned,
    ScrollDelta,
    ScrollMotion,
    ScrollCommit,
}

impl PropertyUpdate {
    #[inline]
    pub fn layer_id(&self) -> RetainedLayerId {
        match *self {
            Self::SetTranslation { id, .. }
            | Self::SetOpacity { id, .. }
            | Self::SetClip { id, .. }
            | Self::SetPopulatedRange { id, .. }
            | Self::SetPinnedForComposition { id, .. }
            | Self::ScrollDelta { id, .. }
            | Self::ScrollImpulse { id, .. }
            | Self::StopScrollMomentum { id }
            | Self::ScrollCommit { id, .. } => id,
        }
    }

    #[inline]
    fn slot(&self) -> PropSlot {
        match *self {
            Self::SetTranslation { .. } => PropSlot::Translation,
            Self::SetOpacity { .. } => PropSlot::Opacity,
            Self::SetClip { .. } => PropSlot::Clip,
            Self::SetPopulatedRange { .. } => PropSlot::PopulatedRange,
            Self::SetPinnedForComposition { .. } => PropSlot::Pinned,
            Self::ScrollDelta { .. } => PropSlot::ScrollDelta,
            Self::ScrollImpulse { .. } | Self::StopScrollMomentum { .. } => PropSlot::ScrollMotion,
            Self::ScrollCommit { .. } => PropSlot::ScrollCommit,
        }
    }
}

/// One ordered operation inside a [`ScenePatch`].
#[derive(Clone, Debug, PartialEq)]
pub enum PatchOp {
    Structural(StructuralOp),
    Property(PropertyUpdate),
}

/// Versioned, generation-fenced incremental update sent from app to presenter.
#[derive(Clone, Debug, PartialEq)]
pub struct ScenePatch {
    /// First monotonic patch sequence number covered by this patch.
    pub seq: u64,
    /// Last monotonic patch sequence number covered (equals `seq` unless coalesced in transit).
    pub end_seq: u64,
    pub scene_gen: SceneGeneration,
    pub surface_gen: SurfaceGeneration,
    pub device_gen: DeviceGeneration,
    pub ops: Vec<PatchOp>,
    /// Number of superseded property updates folded away while building or coalescing this patch.
    pub coalesced_count: u64,
}

impl ScenePatch {
    /// Creates an empty single-sequence patch (`end_seq == seq`).
    pub fn new(
        seq: u64,
        scene_gen: SceneGeneration,
        surface_gen: SurfaceGeneration,
        device_gen: DeviceGeneration,
    ) -> Self {
        Self {
            seq,
            end_seq: seq,
            scene_gen,
            surface_gen,
            device_gen,
            ops: Vec::new(),
            coalesced_count: 0,
        }
    }

    pub fn with_structural(mut self, op: StructuralOp) -> Self {
        self.ops.push(PatchOp::Structural(op));
        self
    }

    pub fn with_property(mut self, op: PropertyUpdate) -> Self {
        self.ops.push(PatchOp::Property(op));
        self
    }

    /// Returns `true` when this patch contains at least one non-droppable [`StructuralOp`].
    pub fn has_structural_ops(&self) -> bool {
        self.ops
            .iter()
            .any(|op| matches!(op, PatchOp::Structural(_)))
    }

    /// Coalesces superseded property updates between structural and phase barriers in place.
    ///
    /// Structural operations remain in their exact authored order. Returns the number of newly
    /// folded property updates.
    pub fn coalesce_in_place(&mut self) -> u64 {
        // Coalescing never adds ops, so the input count bounds the output.
        let mut batch = PatchBatch {
            ops: Vec::with_capacity(self.ops.len()),
            ..PatchBatch::default()
        };
        for op in self.ops.drain(..) {
            match op {
                PatchOp::Structural(s) => batch.push_structural(s),
                PatchOp::Property(p) => batch.push_property(p),
            }
        }
        let folded = batch.coalesced_count();
        self.ops = batch.into_ops();
        self.coalesced_count = self.coalesced_count.saturating_add(folded);
        folded
    }

    /// Attempts to coalesce a contiguous property-only `newer` patch into `self`.
    ///
    /// Returns `Err(newer)` unmodified if `newer` carries any [`StructuralOp`], has an inverted
    /// sequence range (`end_seq < seq`), crosses a surface/device generation, or is not strictly
    /// contiguous (`newer.seq != self.end_seq + 1`).
    pub fn try_coalesce_property_only(&mut self, newer: Self) -> Result<u64, Self> {
        if self.end_seq < self.seq
            || newer.end_seq < newer.seq
            || newer.has_structural_ops()
            || newer.surface_gen != self.surface_gen
            || newer.device_gen != self.device_gen
            || newer.seq != self.end_seq.wrapping_add(1)
        {
            return Err(newer);
        }
        self.end_seq = newer.end_seq;
        self.scene_gen = newer.scene_gen;
        self.coalesced_count = self.coalesced_count.saturating_add(newer.coalesced_count);
        self.ops.extend(newer.ops);
        Ok(self.coalesce_in_place())
    }
}

/// Full authoritative scene snapshot used for initial load and recovery after a sequence gap,
/// bounded channel overflow, surface change, or device loss.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneSnapshot {
    pub scene_gen: SceneGeneration,
    pub surface_gen: SurfaceGeneration,
    pub device_gen: DeviceGeneration,
    /// Sequence number expected on the next incremental [`ScenePatch`] after this snapshot.
    pub next_seq: u64,
    pub viewport: PresentRect,
    pub dpi_scale: f32,
    /// Complete list of retained layers in back-to-front painter order.
    pub layers: Vec<RetainedLayerDesc>,
}

impl SceneSnapshot {
    pub fn new(
        scene_gen: SceneGeneration,
        surface_gen: SurfaceGeneration,
        device_gen: DeviceGeneration,
        next_seq: u64,
        viewport: PresentRect,
        dpi_scale: f32,
        layers: Vec<RetainedLayerDesc>,
    ) -> Self {
        Self {
            scene_gen,
            surface_gen,
            device_gen,
            next_seq,
            viewport,
            dpi_scale,
            layers,
        }
    }
}

/// Why the presenter requested a full authoritative [`SceneSnapshot`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SnapshotReason {
    /// An incremental patch arrived before any initial snapshot was committed.
    Uninitialized,
    /// An incremental patch skipped or repeated a sequence number.
    SequenceGap { expected: u64, got: u64 },
    /// The bounded native channel filled with non-coalesceable updates.
    ChannelOverflow { expected_seq: u64 },
    /// The presentation surface generation changed (recreate/reconfigure).
    SurfaceChanged { surface_gen: SurfaceGeneration },
    /// The graphics device generation changed (device lost / recovered).
    DeviceLost { device_gen: DeviceGeneration },
    /// Caller explicitly requested a snapshot reset.
    Explicit,
}

/// Error returned when an incremental [`ScenePatch`] cannot be applied directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PatchApplyError {
    /// Presenter requires a full [`SceneSnapshot`] before accepting incremental patches.
    NeedsSnapshot(SnapshotReason),
    /// Patch carried a mismatched [`SurfaceGeneration`].
    StaleSurface {
        expected: SurfaceGeneration,
        got: SurfaceGeneration,
    },
    /// Patch carried a mismatched [`DeviceGeneration`].
    StaleDevice {
        expected: DeviceGeneration,
        got: DeviceGeneration,
    },
    /// Presenter has already been shut down.
    Stopped,
}

/// Notification that an opt-in layer carried an excluded Phase 1 trait and fell back gracefully
/// to the standard rendering path instead of entering the retained scene.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FallbackRejection {
    pub layer: RetainedLayerId,
    pub reason: FallbackReason,
}
