//! Strictly lazy per-window bridge wiring [`InlinePresenter`] / native [`ThreadedPresenter`]
//! into `RuntimeCore` paint, composition, host scanout feedback, and `PresentedFrame` hit-testing.
//!
//! When a window contains zero opt-in retained layers, `PaintState::present` stays `None`:
//! 0 heap allocations, 0 background threads, 0 wakeups, and 0 frame-time cost.

#[cfg(any(feature = "retained-layers", test))]
use std::collections::VecDeque;
#[cfg(any(not(target_arch = "wasm32"), feature = "retained-layers", test))]
use std::sync::Arc;
#[cfg(all(not(target_arch = "wasm32"), any(feature = "retained-layers", test)))]
use std::sync::{Mutex, atomic::AtomicBool};

#[cfg(any(feature = "retained-layers", test))]
use rune_core::{fx::FxHashMap, time::Instant};
use rune_motion::{NodeId, Vec2};
#[cfg(any(feature = "retained-layers", test))]
use rune_paint::Instance;

use super::content::{RetainedLayerContent, RetainedLayerSpec};
use super::geom::{PopulatedRange, PresentRect};
use super::registry::TargetRegistry;
#[cfg(all(not(target_arch = "wasm32"), any(feature = "retained-layers", test)))]
use super::threaded::ThreadedPresenter;
use super::types::{FallbackReason, LayerTraits, RetainedLayerId};
#[cfg(any(feature = "retained-layers", test))]
use super::{
    composite::CompositeShifts,
    content::LayerContentKey,
    feedback::PresenterFeedback,
    inline::InlinePresenter,
    pose::{PoseFastPathState, PoseTelemetry},
    types::{
        DeviceGeneration, FrameId, HitRegion, ResourceFence, SceneGeneration, ScrollConfig,
        SurfaceGeneration, TargetGeneration, TargetId, sanitize_scale,
    },
};

#[cfg(any(feature = "retained-layers", test))]
mod base_sync;
#[cfg(any(feature = "retained-layers", test))]
mod commit;
#[cfg(any(feature = "retained-layers", test))]
mod executor;
#[cfg(any(feature = "retained-layers", test))]
pub(crate) mod host_hit;
mod latch;
#[cfg(any(feature = "retained-layers", test))]
mod pool;
#[cfg(any(feature = "retained-layers", test))]
use latch::used;
#[cfg(test)]
mod pool_tests;
#[cfg(any(feature = "retained-layers", test))]
mod pose;
#[cfg(any(feature = "retained-layers", test))]
pub use pose::{ArmAttemptEvent, ArmAttemptState, step_arm_attempt};
#[cfg(not(any(feature = "retained-layers", test)))]
mod stub;
#[cfg(not(any(feature = "retained-layers", test)))]
pub use stub::{ArmAttemptEvent, ArmAttemptState, PresentBridge, step_arm_attempt};

/// Maximum in-flight host drawable-to-[`FrameId`] correlations retained per window.
#[cfg(any(feature = "retained-layers", test))]
const MAX_PENDING_HOST_FRAMES: usize = 64;

/// Native callback invoked on the `ThreadedPresenter` worker thread (with zero internal presenter
/// locks held) before waking the host. Returning `true` indicates the callback handled the frame
/// (e.g. an active off-UI-thread Metal pose lease) and suppresses the coalesced host wake.
#[cfg(not(target_arch = "wasm32"))]
pub type BridgeFrameHook =
    Arc<dyn Fn(&super::frame::PresentedFrame) -> bool + Send + Sync + 'static>;

#[cfg(any(feature = "retained-layers", test))]
static BRIDGE_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.present.bridge");

#[cfg(any(feature = "retained-layers", test))]
struct BridgeGauge(procwatch::Lease);

#[cfg(any(feature = "retained-layers", test))]
impl Default for BridgeGauge {
    fn default() -> Self {
        Self(procwatch::Lease::empty(&BRIDGE_GAUGE))
    }
}

#[cfg(any(feature = "retained-layers", test))]
impl BridgeGauge {
    #[inline]
    fn set(&mut self, bytes: usize) {
        if procwatch::gauges_enabled() {
            self.0.set(bytes);
        }
    }
}

/// Active presenter executor selected lazily on first retained layer (explicit state machine).
#[cfg(any(feature = "retained-layers", test))]
enum Executor {
    Inline(Box<InlinePresenter>),
    #[cfg(not(target_arch = "wasm32"))]
    Threaded(ThreadedPresenter),
}

/// Live presentation pose carried seamlessly onto the standard paint path whenever a retained
/// layer falls back (preventing scroll jumps to top or flashing hidden `opacity == 0.0` layers).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FallbackPose {
    pub translation: Vec2,
    pub opacity: f32,
    pub scroll_delta: Vec2,
    pub force_isolated: bool,
    pub has_active_motion: bool,
}

/// Snapshot of the last committed per-layer properties used to emit minimal incremental patches
/// without restarting active springs on unrelated view rebuilds or layout bounds changes.
#[cfg(any(feature = "retained-layers", test))]
#[derive(Clone, Debug)]
struct CommittedLayerMeta {
    generation: TargetGeneration,
    content_key: LayerContentKey,
    content_hash: u64,
    base_bounds: PresentRect,
    base_clip: PresentRect,
    translation: Vec2,
    opacity: f32,
    force_isolated: bool,
    pinned_for_composition: bool,
    independent_present: bool,
    scroll: Option<ScrollConfig>,
    last_scroll_impulse_seq: Option<u64>,
    resource_fences: Arc<[ResourceFence]>,
    hit_regions: Arc<[HitRegion]>,
}

/// Active per-frame paint capture opened when entering an `El::retained_layer` node (either
/// eligible for retention or tracking a fallback subtree so live pose applies seamlessly).
#[derive(Clone, Debug)]
pub struct OpenRetainedCapture {
    pub node_index: usize,
    pub root_node: NodeId,
    pub spec: RetainedLayerSpec,
    pub layer_depth: usize,
    pub inst_start: usize,
    pub surface_start: usize,
    pub hit_start: usize,
    pub wheel_start: usize,
    pub help_start: usize,
    pub drop_start: usize,
    pub overlay_start: usize,
    pub shader_start: usize,
    pub mask_start: usize,
    pub material_start: usize,
    pub base_bounds: PresentRect,
    pub base_clip: PresentRect,
    pub outer_clip_px: [f32; 4],
    /// Expanded device-pixel cull bounds used while capturing descendants.
    pub cull_rect_px: [f32; 4],
    pub dpi_scale: f32,
    pub baked_scroll_offset: Vec2,
    pub proven_interval: PopulatedRange,
    pub scroll_axes_mask: u8,
    pub culled_any: bool,
    pub fixed_viewport_box: bool,
    pub children_active: bool,
    pub cycles_active: bool,
    pub budget_exceeded: bool,
    pub early_traits: LayerTraits,
    pub has_pose_blocking_descendants: bool,
    pub early_fallback: Option<FallbackReason>,
    pub duplicate_id: bool,
}

/// In-flight correlation between a host `FrameEncoded`/`FramePresented` submission and a
/// presenter [`FrameId`].
#[cfg(any(feature = "retained-layers", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingHostFrame {
    frame_seq: Option<u64>,
    drawable_seq: Option<u64>,
    present_frame_id: FrameId,
}

/// One captured layer from the current paint pass awaiting commit into [`PresentBridge`].
#[derive(Clone, Debug)]
// Stored inline in `frame_captures` (typically 1-2 reused entries) to avoid per-frame `Box` allocs.
#[allow(clippy::large_enum_variant)]
pub enum CapturedLayer {
    Eligible {
        spec: RetainedLayerSpec,
        content: RetainedLayerContent,
    },
    Fallback {
        id: RetainedLayerId,
        traits: LayerTraits,
        reason: FallbackReason,
        pose: FallbackPose,
        /// Duplicate `RetainedLayerId` in the same frame: emit advisory without deleting the first.
        duplicate_id: bool,
    },
}

/// Borrowed or shared handle to the live [`TargetRegistry`] paired with a selected frame.
pub enum SelectedTargets<'a> {
    Borrowed(&'a TargetRegistry),
    #[cfg(not(target_arch = "wasm32"))]
    Shared(Arc<TargetRegistry>),
}

impl AsRef<TargetRegistry> for SelectedTargets<'_> {
    #[inline]
    fn as_ref(&self) -> &TargetRegistry {
        match self {
            Self::Borrowed(r) => r,
            #[cfg(not(target_arch = "wasm32"))]
            Self::Shared(arc) => arc,
        }
    }
}

/// Lazy per-window controller connecting Rune's paint stream, window host scanout feedback, and
/// pointer hit-testing to `InlinePresenter` or native `ThreadedPresenter`.
#[cfg(any(feature = "retained-layers", test))]
pub struct PresentBridge {
    executor: Executor,
    epoch: Instant,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    virtual_clock: bool,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    refresh_hz: f64,
    history_capacity: usize,
    host_supports_present_feedback: bool,
    has_confirmed_frame: bool,
    viewport: PresentRect,
    dpi_scale: f32,
    scene_gen: SceneGeneration,
    surface_gen: SurfaceGeneration,
    device_gen: DeviceGeneration,
    next_seq: u64,
    next_content_key: LayerContentKey,
    needs_snapshot: bool,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    last_surface_swap_gen: Option<u64>,
    last_composited_frame_id: Option<FrameId>,
    /// Last `FrameId` whose predicted scanout deadline was stamped by the host.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    last_target_stamped_frame_id: Option<FrameId>,
    built_this_frame: bool,
    has_base_stream: bool,
    /// Open capture stack slot (at most one: nested retained layers fall back cleanly).
    pub open_capture: Option<OpenRetainedCapture>,
    /// Retained layer ids whose fallback slice replay was rejected this frame and must paint fresh
    /// with their live pose baked through `RigidGlide` on the same-frame retry pass.
    pub fallback_fresh_ids: Vec<(RetainedLayerId, FallbackReason)>,
    /// Set when a late retained fallback rejects stale slice replay and requests a same-frame retry.
    pub retry_fallback_build: bool,
    /// Active fallback capture whose live pose was baked directly into `build()` (`(node_index,
    /// gliding, scroll_delta, scroll_moving)`).
    pub open_fallback_baked: Option<(usize, bool, Vec2, bool)>,
    /// Per-build scratch of captured eligible + fallback layers.
    pub frame_captures: Vec<CapturedLayer>,
    /// `inst_start` positions drained during the current `build()`.
    pub drained_z_slots: Vec<usize>,
    /// Non-retained `(node_id, inst_start, inst_end, opened_layer)` spans recorded during
    /// `build()` when `PaintKeep::recording` is off so chrome certification always proves exact
    /// emitted suffix slots.
    pub chrome_paint_spans: Vec<(NodeId, u32, u32, bool)>,
    /// Retained content entries backing the currently live eligible layers.
    pub contents: Vec<RetainedLayerContent>,
    /// Cached prior `Arc<Vec<Instance>>` by layer id for fallback pose & remount reuse.
    prev_contents: FxHashMap<RetainedLayerId, RetainedLayerContent>,
    /// Bounded pool of retired capture buffers reused across steady-state retained commits.
    capture_pool: pool::CaptureBufferPool,
    /// Preserved live poses for layers currently rendered on the multi-frame fallback path.
    last_fallback_poses: FxHashMap<RetainedLayerId, FallbackPose>,
    /// Monotonic generation counters per retained layer id (survives remove + re-insert).
    layer_gens: FxHashMap<RetainedLayerId, TargetGeneration>,
    /// Monotonic generation counters per hit target id (survives remove + re-insert).
    target_gens: FxHashMap<TargetId, TargetGeneration>,
    /// Lower bound assigned to newly seen layer IDs so pruned retired IDs never reuse an older
    /// generation if re-inserted later.
    layer_gen_floor: TargetGeneration,
    /// Lower bound assigned to newly seen target IDs so pruned retired IDs never reuse an older
    /// generation if re-inserted later.
    target_gen_floor: TargetGeneration,
    /// Last committed specs for minimal incremental `ScenePatch` diffing.
    committed: FxHashMap<RetainedLayerId, CommittedLayerMeta>,
    /// Last committed back-to-front painter order of eligible retained layer ids.
    committed_order: Vec<RetainedLayerId>,
    /// Non-retained base instance stream saved for presenter-only re-composition and `PaintKeep`
    /// restoration at the start of the next `build()`.
    pub base_instances: Vec<Instance>,
    /// Non-retained base mark words when `RuntimeCore::track_marks` is active.
    pub base_marks: Option<Vec<u32>>,
    /// Non-retained base `HitState::overlay_hits` restored at `begin_paint` and spliced with live
    /// retained `.hit()` rects so `Runtime::hit_regions()` stays accurate.
    pub base_overlay_hits: Vec<[f32; 4]>,
    /// Base `SurfaceDraw::before_instance` offsets before retained splicing.
    pub base_surface_offsets: Vec<u32>,
    /// Base `ElementShaderDraw::layer_instance` offsets before retained splicing.
    pub base_shader_offsets: Vec<u32>,
    /// Base `LayerMaskDraw::layer_instance` offsets before retained splicing.
    pub base_mask_offsets: Vec<u32>,
    /// Scratch shift table reused across composites.
    pub shifts: CompositeShifts,
    /// Per-layer splice records `(z_slot, content_idx, surface_slot, inserted)` in composite order.
    spliced_captures: Vec<(usize, usize, usize, usize)>,
    /// Bounded FIFO correlating host drawable sequences with presenter `FrameId`s.
    pending_present: VecDeque<PendingHostFrame>,
    /// Fallback rejections emitted before a layer ever entered the presenter.
    local_feedback: VecDeque<PresenterFeedback>,
    /// Cached bitmask of glyph atlas pages referenced across all live retained layers.
    glyph_pages: u32,
    /// Explicit GPU pose-only fast-path state machine (`Full -> Armed -> PosePending -> Armed`).
    pose_state: PoseFastPathState,
    /// Admission and exact rejection-reason telemetry for GPU pose-only scrolling.
    pose_telemetry: PoseTelemetry,
    /// Set when a pose-eligible wheel delta arrived since the last frame.
    pending_pose_wheel: bool,
    /// Set lazily when a wheel/trackpad gesture targets an unarmed pose-eligible retained viewport.
    lazy_pose_arm: pose::LazyPoseArmRequest,
    /// Tracks consecutive arm-then-reject cycles with zero admitted `PoseOnly` frames.
    pose_arm_yield: pose::PoseArmYield,
    /// Monotonic revision bumped whenever `base_instances` is saved on a normal commit.
    base_stream_rev: u64,
    /// Whether the most recent `commit_captures` emitted a snapshot or non-empty patch.
    last_commit_had_ops: bool,
    /// Cached fingerprint of the currently saved base stream (`save_base_and_composite`) so
    /// `begin_paint` takes it in O(1) without re-hashing unchanged `base_instances`.
    saved_base_fingerprint: Option<host_hit::BaseStreamFingerprint>,
    /// Fingerprint of the previous frame's base stream captured in `begin_paint` before swap.
    prev_base_fingerprint: Option<host_hit::BaseStreamFingerprint>,
    /// `true` while the swapped-out `base_instances`/`base_marks`/`base_overlay_hits` buffers
    /// still hold the exact composited output of `last_composited_frame_id`.
    saved_composited_valid: bool,
    /// Post-composition `(instances.len(), marks_len, overlay_hits.len())` from the last
    /// `composite_and_splice` so `begin_paint` detects post-composition appends (tooltips,
    /// drag previews) and forces a clean re-splice instead of accumulating them.
    saved_composited_lens: Option<(usize, Option<usize>, usize)>,
    /// Explicit state machine tracking host arming outcomes against `base_stream_rev`.
    arm_attempt: pose::ArmAttemptState,
    /// Set when at least one pose-only frame ran in the current gesture burst so gesture end
    /// triggers a trailing hover refresh.
    pose_burst_needs_hover_refresh: bool,
    chrome_pose_dirty: bool,
    pub(super) pose_baseline_diverged: bool,
    /// Last `(root_node, logical_scroll_y_bits)` applied to runtime scroll chrome + base stream.
    last_applied_chrome: Option<(NodeId, u32)>,
    /// Whether this bridge has been manually driven outside `El::retained_layer`.
    manual_active: bool,
    /// Shared host waker slot read by `ThreadedPresenter`'s observer so attaching the host waker
    /// updates in place without ever destroying or respawning the background thread.
    #[cfg(not(target_arch = "wasm32"))]
    host_waker: Arc<Mutex<Option<rune_core::Waker>>>,
    /// Optional per-frame worker observer hook (e.g. active off-UI-thread Metal pose lease).
    #[cfg(not(target_arch = "wasm32"))]
    frame_hook: Arc<Mutex<Option<BridgeFrameHook>>>,
    /// Coalescing flag preventing repeated worker wakes from flooding the host event loop.
    #[cfg(not(target_arch = "wasm32"))]
    wake_pending: Arc<AtomicBool>,
    /// Counts native `ThreadedPresenter` spawns for regression tests.
    #[cfg(not(target_arch = "wasm32"))]
    threaded_spawn_count: u64,
    gauge: BridgeGauge,
}

#[cfg(any(feature = "retained-layers", test))]
impl PresentBridge {
    #[cold]
    #[inline(never)]
    pub(super) fn new_cold(
        viewport: PresentRect,
        dpi_scale: f32,
        virtual_clock: bool,
        prefer_threaded: bool,
        epoch: Instant,
    ) -> Self {
        let refresh_hz = 120.0;
        let history_capacity = super::types::DEFAULT_HISTORY_CAPACITY;
        let cfg = Self::build_config(refresh_hz, virtual_clock, history_capacity);
        let scale = sanitize_scale(dpi_scale);
        #[cfg(not(target_arch = "wasm32"))]
        let host_waker = Arc::new(Mutex::new(None));
        #[cfg(not(target_arch = "wasm32"))]
        let frame_hook = Arc::new(Mutex::new(None));
        #[cfg(not(target_arch = "wasm32"))]
        let wake_pending = Arc::new(AtomicBool::new(false));
        let executor = Self::spawn_executor(
            cfg,
            viewport,
            scale,
            prefer_threaded,
            epoch,
            #[cfg(not(target_arch = "wasm32"))]
            Arc::clone(&host_waker),
            #[cfg(not(target_arch = "wasm32"))]
            Arc::clone(&frame_hook),
            #[cfg(not(target_arch = "wasm32"))]
            Arc::clone(&wake_pending),
        );
        #[cfg(not(target_arch = "wasm32"))]
        let threaded_spawn_count = u64::from(matches!(executor, Executor::Threaded(_)));
        Self {
            executor,
            epoch,
            virtual_clock,
            refresh_hz,
            history_capacity,
            host_supports_present_feedback: false,
            has_confirmed_frame: false,
            viewport,
            dpi_scale: scale,
            scene_gen: SceneGeneration(0),
            surface_gen: SurfaceGeneration(1),
            device_gen: DeviceGeneration(1),
            next_seq: 1,
            next_content_key: LayerContentKey(1),
            needs_snapshot: true,
            last_surface_swap_gen: None,
            last_composited_frame_id: None,
            last_target_stamped_frame_id: None,
            built_this_frame: false,
            has_base_stream: false,
            open_capture: None,
            fallback_fresh_ids: Vec::new(),
            retry_fallback_build: false,
            open_fallback_baked: None,
            frame_captures: Vec::new(),
            drained_z_slots: Vec::new(),
            chrome_paint_spans: Vec::new(),
            contents: Vec::new(),
            prev_contents: FxHashMap::default(),
            capture_pool: pool::CaptureBufferPool::default(),
            last_fallback_poses: FxHashMap::default(),
            layer_gens: FxHashMap::default(),
            target_gens: FxHashMap::default(),
            layer_gen_floor: TargetGeneration(1),
            target_gen_floor: TargetGeneration(1),
            committed: FxHashMap::default(),
            committed_order: Vec::new(),
            base_instances: Vec::new(),
            base_marks: None,
            base_overlay_hits: Vec::new(),
            base_surface_offsets: Vec::new(),
            base_shader_offsets: Vec::new(),
            base_mask_offsets: Vec::new(),
            shifts: CompositeShifts::default(),
            spliced_captures: Vec::new(),
            pending_present: VecDeque::new(),
            local_feedback: VecDeque::new(),
            glyph_pages: 0,
            pose_state: PoseFastPathState::Full,
            pose_telemetry: PoseTelemetry::default(),
            pending_pose_wheel: false,
            lazy_pose_arm: pose::LazyPoseArmRequest::Idle,
            pose_arm_yield: pose::PoseArmYield::Healthy,
            base_stream_rev: 0,
            last_commit_had_ops: true,
            saved_base_fingerprint: None,
            prev_base_fingerprint: None,
            saved_composited_valid: false,
            saved_composited_lens: None,
            arm_attempt: pose::ArmAttemptState::Untried,
            pose_burst_needs_hover_refresh: false,
            chrome_pose_dirty: false,
            pose_baseline_diverged: false,
            last_applied_chrome: None,
            manual_active: false,
            #[cfg(not(target_arch = "wasm32"))]
            host_waker,
            #[cfg(not(target_arch = "wasm32"))]
            frame_hook,
            #[cfg(not(target_arch = "wasm32"))]
            wake_pending,
            #[cfg(not(target_arch = "wasm32"))]
            threaded_spawn_count,
            gauge: BridgeGauge::default(),
        }
    }

    /// Monotonic epoch used to convert host [`Instant`]s to presenter seconds.
    #[doc(hidden)]
    #[inline]
    pub fn epoch(&self) -> Instant {
        self.epoch
    }

    /// Current committed scene generation for this bridge.
    #[inline]
    pub fn scene_gen(&self) -> SceneGeneration {
        if !used() {
            return SceneGeneration(0);
        }
        self.scene_gen
    }

    /// Converts a monotonic host [`Instant`] to seconds since [`Self::epoch`].
    #[inline]
    pub fn secs_for_instant(&self, at: Instant) -> f64 {
        if !used() {
            return 0.0;
        }
        at.saturating_duration_since(self.epoch).as_secs_f64()
    }

    /// Returns `true` while any eligible retained layer is live (or manually driven).
    #[inline]
    pub fn has_active_layers(&self) -> bool {
        used() && (!self.contents.is_empty() || self.manual_active)
    }

    #[cold]
    #[inline(never)]
    pub(super) fn has_busy_layers_cold(&self) -> bool {
        if self.manual_active || self.open_capture.is_some() || self.needs_snapshot {
            return true;
        }
        if self.contents.is_empty() {
            return self.is_animating();
        }
        !self.has_base_stream
            || self.last_composited_frame_id.is_none()
            || self.is_animating()
            || self.has_uncomposited_frame()
    }

    #[cold]
    #[inline(never)]
    pub(super) fn has_upload_prefix_blocker_cold(&self) -> bool {
        if self.manual_active || self.open_capture.is_some() || self.needs_snapshot {
            return true;
        }
        if self.contents.is_empty() {
            return false;
        }
        !self.has_base_stream
            || self.last_composited_frame_id.is_none()
            || self.has_uncomposited_frame()
            || self.pose_baseline_diverged
    }

    #[cold]
    #[inline(never)]
    pub(super) fn has_captured_id_cold(&self, id: RetainedLayerId) -> bool {
        self.frame_captures.iter().any(|c| match c {
            CapturedLayer::Eligible { spec, .. } => spec.id == id,
            CapturedLayer::Fallback { id: fid, .. } => *fid == id,
        })
    }

    #[cold]
    #[inline(never)]
    pub(super) fn has_pending_confirmations_cold(&self) -> bool {
        self.pending_present
            .iter()
            .any(|p| p.drawable_seq.is_some())
    }

    /// Number of currently queued host drawable/frame correlations awaiting confirmation.
    #[inline]
    pub fn pending_present_count(&self) -> usize {
        if !used() {
            return 0;
        }
        self.pending_present.len()
    }

    #[cold]
    #[inline(never)]
    pub(super) fn max_pending_drawable_seq_cold(&self) -> Option<u64> {
        self.pending_present
            .iter()
            .filter_map(|p| p.drawable_seq)
            .max()
    }

    #[cold]
    #[inline(never)]
    pub(super) fn has_independent_present_layer_cold(&self) -> bool {
        !self.contents.is_empty()
            && self.contents.iter().any(|c| {
                self.committed
                    .get(&c.layer_id)
                    .is_some_and(|m| m.independent_present)
            })
    }

    #[cold]
    #[inline(never)]
    pub(super) fn single_layer_wants_independent_present_cold(&self) -> bool {
        self.contents.len() == 1
            && self
                .committed
                .get(&self.contents[0].layer_id)
                .is_some_and(|m| m.independent_present)
    }

    /// Records whether the hosting window currently reports real scanout confirmation feedback.
    #[inline]
    pub fn set_host_supports_present_feedback(&mut self, supported: bool) {
        if !used() {
            return;
        }
        self.host_supports_present_feedback = supported;
    }

    /// Returns `true` while an `independent_present` layer is live on a feedback-capable host
    /// after Frame 1 confirms, requiring pointer and cursor hit-testing to resolve strictly
    /// against confirmed frames (`allow_predicted_fallback = false`).
    #[inline]
    pub fn uses_confirmed_only_hits(&self) -> bool {
        used()
            && self.host_supports_present_feedback
            && self.has_confirmed_frame
            && self.has_independent_present_layer_cold()
    }

    /// Updates cached composited/armed tracking after an off-UI-thread lease presents `frame_id`.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn note_lease_frame_presented(&mut self, frame_id: FrameId, translation: Vec2) {
        if !used() {
            return;
        }
        self.saved_composited_valid = false;
        self.pose_baseline_diverged = true;
        self.saved_composited_lens = None;
        self.last_composited_frame_id = Some(frame_id);
        if let Some(armed) = self.pose_state.armed_mut() {
            armed.last_frame_id = frame_id;
            armed.last_translation = translation;
        }
    }

    #[cfg(target_os = "windows")]
    #[cold]
    #[inline(never)]
    pub(super) fn extend_waiting_drawables_cold(&self, out: &mut Vec<u64>) {
        for p in &self.pending_present {
            if let Some(seq) = p.drawable_seq
                && !out.contains(&seq)
            {
                out.push(seq);
            }
        }
    }

    /// Clears pending host drawable correlations (called on surface loss, hide, or unsupported clock).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub fn clear_pending_confirmations(&mut self) {
        if used() {
            self.pending_present.clear();
        }
    }

    /// Bitmask of glyph atlas pages sampled across all live retained layer slices.
    #[inline]
    pub fn pinned_glyph_pages(&self) -> u32 {
        if !used() {
            return 0;
        }
        self.glyph_pages
    }

    /// Returns `true` when a retained capture drained instances strictly inside an ancestor layer
    /// opened at `layer_start` during the current `build()`.
    #[inline]
    pub fn drained_after(&self, layer_start: usize) -> bool {
        used() && self.drained_z_slots.iter().any(|&slot| slot > layer_start)
    }

    /// Returns `true` when `begin_paint` will swap a saved pre-composite base stream back into
    /// `RuntimeCore::instances`.
    #[inline]
    pub fn has_base_stream(&self) -> bool {
        used() && self.has_base_stream
    }

    #[cold]
    #[inline(never)]
    pub(super) fn has_uncomposited_frame_cold(&self) -> bool {
        self.has_base_stream
            && !self.contents.is_empty()
            && self
                .latest_frame()
                .is_some_and(|f| Some(f.frame_id) != self.last_composited_frame_id)
    }

    #[cold]
    #[inline(never)]
    pub(super) fn begin_paint_cold(
        &mut self,
        instances: &mut Vec<Instance>,
        marks: &mut Vec<u32>,
        overlay_hits: &mut Vec<[f32; 4]>,
    ) {
        self.open_capture = None;
        self.fallback_fresh_ids.clear();
        self.retry_fallback_build = false;
        self.open_fallback_baked = None;
        self.frame_captures.clear();
        self.drained_z_slots.clear();
        self.chrome_paint_spans.clear();
        self.chrome_pose_dirty = false;
        self.pose_baseline_diverged = false;
        self.last_applied_chrome = None;
        self.built_this_frame = false;
        self.reset_pose_to_full_quiet();
        if self.has_base_stream {
            let fp = match self.saved_base_fingerprint.take() {
                Some(fp) => fp,
                None => {
                    self.saved_composited_valid = false;
                    self.compute_base_fingerprint()
                }
            };
            let post_lens_match = self.saved_composited_lens.is_some_and(
                |(inst_len, marks_len, ov_len)| {
                    instances.len() == inst_len
                        && overlay_hits.len() == ov_len
                        && marks_len.is_none_or(|ml| marks.len() == ml)
                },
            );
            if !post_lens_match {
                self.saved_composited_valid = false;
            }
            self.prev_base_fingerprint = Some(fp);
            core::mem::swap(instances, &mut self.base_instances);
            if let Some(base_marks) = self.base_marks.as_mut() {
                core::mem::swap(marks, base_marks);
            }
            core::mem::swap(overlay_hits, &mut self.base_overlay_hits);
            self.has_base_stream = false;
        } else {
            self.prev_base_fingerprint = None;
            self.saved_base_fingerprint = None;
            self.saved_composited_valid = false;
            self.saved_composited_lens = None;
        }
    }

    /// Invalidates the cached base-stream fingerprint and swapped composited output after an
    /// out-of-band mutation to `base_instances` or live `contents`.
    #[inline]
    pub fn invalidate_base_fingerprint(&mut self) {
        if !used() {
            return;
        }
        self.saved_base_fingerprint = None;
        self.saved_composited_valid = false;
        self.saved_composited_lens = None;
    }

    #[cold]
    #[inline(never)]
    pub(super) fn reset_retry_pass_cold(&mut self) {
        self.open_capture = None;
        self.open_fallback_baked = None;
        self.frame_captures.clear();
        self.drained_z_slots.clear();
        self.chrome_paint_spans.clear();
        self.chrome_pose_dirty = false;
        self.pose_baseline_diverged = false;
        self.last_applied_chrome = None;
        self.retry_fallback_build = false;
    }

    /// Clears `built_this_frame` and returns whether `build()` already ran and composited this turn.
    #[inline]
    pub fn take_built_this_frame(&mut self) -> bool {
        used() && core::mem::take(&mut self.built_this_frame)
    }

    #[cold]
    #[inline(never)]
    pub(super) fn clear_base_stream_cold(&mut self) {
        self.has_base_stream = false;
        self.saved_base_fingerprint = None;
        self.prev_base_fingerprint = None;
        self.saved_composited_valid = false;
        self.saved_composited_lens = None;
        self.base_instances.clear();
        self.base_marks = None;
        self.base_overlay_hits.clear();
        self.base_surface_offsets.clear();
        self.base_shader_offsets.clear();
        self.base_mask_offsets.clear();
        self.shifts.clear();
        self.spliced_captures.clear();
        self.last_composited_frame_id = None;
        self.lazy_pose_arm = pose::LazyPoseArmRequest::Idle;
        self.chrome_pose_dirty = false;
        self.pose_baseline_diverged = false;
        self.last_applied_chrome = None;
        self.reset_pose_to_full_quiet();
    }
}
