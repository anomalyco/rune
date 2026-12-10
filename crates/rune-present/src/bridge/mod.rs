//! Strictly lazy per-window bridge wiring [`InlinePresenter`] / native [`ThreadedPresenter`]
//! into `RuntimeCore` paint, composition, host scanout feedback, and `PresentedFrame` hit-testing.
//!
//! When a window contains zero opt-in retained layers, `PaintState::present` stays `None`:
//! 0 heap allocations, 0 background threads, 0 wakeups, and 0 frame-time cost.

use std::collections::VecDeque;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_motion::{NodeId, Vec2};
use rune_paint::Instance;
use rustc_hash::FxHashMap;

use super::composite::CompositeShifts;
use super::content::{LayerContentKey, RetainedLayerContent, RetainedLayerSpec};
use super::feedback::PresenterFeedback;
use super::frame::PresenterConfig;
use super::geom::PresentRect;
use super::pose::{PoseFastPathState, PoseRejectReason, PoseTelemetry};
use super::inline::InlinePresenter;
use super::registry::TargetRegistry;
#[cfg(not(target_arch = "wasm32"))]
use super::threaded::{ThreadedPacing, ThreadedPresenter};
use super::types::{
    CompositingMode, DeviceGeneration, FallbackReason, FrameId, HitRegion, LayerTraits,
    ResourceFence, RetainedLayerId, SceneGeneration, ScrollConfig, SurfaceGeneration,
    TargetGeneration, TargetId, sanitize_scale,
};
use rune_core::time::Instant;

mod base_sync;
mod commit;
mod host_hit;
mod pose;

/// Maximum in-flight host drawable-to-[`FrameId`] correlations retained per window.
const MAX_PENDING_HOST_FRAMES: usize = 64;

static BRIDGE_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.present.bridge");

struct BridgeGauge(procwatch::Lease);

impl Default for BridgeGauge {
    fn default() -> Self {
        Self(procwatch::Lease::empty(&BRIDGE_GAUGE))
    }
}

impl BridgeGauge {
    #[inline]
    fn set(&mut self, bytes: usize) {
        if procwatch::gauges_enabled() {
            self.0.set(bytes);
        }
    }
}

/// Active presenter executor selected lazily on first retained layer (explicit state machine).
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
}

/// Snapshot of the last committed per-layer properties used to emit minimal incremental patches
/// without restarting active springs on unrelated view rebuilds or layout bounds changes.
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
    scroll: Option<ScrollConfig>,
    last_scroll_impulse_seq: Option<u64>,
    resource_fences: Vec<ResourceFence>,
    hit_regions: Vec<HitRegion>,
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
    /// Expanded device-pixel cull bounds used while capturing descendants so scrolled-off rows
    /// inside `PopulatedRange` and off-screen drawers paint into `Arc<[Instance]>`.
    pub cull_rect_px: [f32; 4],
    pub dpi_scale: f32,
    pub early_traits: LayerTraits,
    /// When `Some`, early static detection already routed this subtree to standard paint; closing
    /// applies the layer's live fallback translation, scroll offset, and isolated opacity.
    pub early_fallback: Option<FallbackReason>,
    /// True when this node duplicated an already-seen `RetainedLayerId` in the same frame so
    /// committing it will NOT remove the first node's live retained entry.
    pub duplicate_id: bool,
}

/// In-flight correlation between a host `FrameEncoded`/`FramePresented` submission and a
/// presenter [`FrameId`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingHostFrame {
    frame_seq: Option<u64>,
    drawable_seq: Option<u64>,
    present_frame_id: FrameId,
}

/// One captured layer from the current paint pass awaiting commit into [`PresentBridge`].
#[derive(Clone, Debug)]
pub enum CapturedLayer {
    Eligible {
        spec: Box<RetainedLayerSpec>,
        content: Box<RetainedLayerContent>,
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
pub struct PresentBridge {
    executor: Executor,
    epoch: Instant,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    virtual_clock: bool,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    refresh_hz: f64,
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
    /// Last `FrameId` whose predicted scanout deadline was stamped by the host (stamp once per
    /// `FrameId` so re-presenting an unchanged settled frame does not push its deadline forward).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    last_target_stamped_frame_id: Option<FrameId>,
    built_this_frame: bool,
    has_base_stream: bool,
    /// Open capture stack slot (at most one: nested retained layers fall back cleanly).
    pub open_capture: Option<OpenRetainedCapture>,
    /// Per-build scratch of captured eligible + fallback layers.
    pub frame_captures: Vec<CapturedLayer>,
    /// `inst_start` positions drained during the current `build()`, preventing enclosing ancestor
    /// opacity layers from folding empty before retained slices are spliced back in.
    pub drained_z_slots: Vec<usize>,
    /// Retained content entries backing the currently live eligible layers.
    pub contents: Vec<RetainedLayerContent>,
    /// Cached prior `Arc<[Instance]>` by layer id for zero-copy reuse on unchanged content.
    prev_contents: FxHashMap<RetainedLayerId, RetainedLayerContent>,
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
    /// Monotonic revision bumped whenever `base_instances` is saved on a normal commit.
    base_stream_rev: u64,
    /// Whether this bridge has been manually driven outside `El::retained_layer`.
    manual_active: bool,
    /// Shared host waker slot read by `ThreadedPresenter`'s observer so attaching the host waker
    /// updates in place without ever destroying or respawning the background thread.
    #[cfg(not(target_arch = "wasm32"))]
    host_waker: Arc<Mutex<Option<rune_core::Waker>>>,
    /// Coalescing flag preventing repeated worker wakes from flooding the host event loop.
    #[cfg(not(target_arch = "wasm32"))]
    wake_pending: Arc<AtomicBool>,
    /// Counts native `ThreadedPresenter` spawns for regression tests.
    #[cfg(not(target_arch = "wasm32"))]
    threaded_spawn_count: u64,
    gauge: BridgeGauge,
}

impl Drop for PresentBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl PresentBridge {
    /// Creates a new lazy bridge. In headless mode (`virtual_clock == true`), default predicted
    /// scanout lead is `0.0` s so frame-0 hits at the same virtual timestamp resolve immediately
    /// while explicit future `FrameEncoded::presents_at()` targets and newer frames stay rejected.
    pub fn new(
        viewport: PresentRect,
        dpi_scale: f32,
        virtual_clock: bool,
        prefer_threaded: bool,
        epoch: Instant,
    ) -> Self {
        let refresh_hz = 120.0;
        let cfg = Self::build_config(refresh_hz, virtual_clock);
        let scale = sanitize_scale(dpi_scale);
        #[cfg(not(target_arch = "wasm32"))]
        let host_waker = Arc::new(Mutex::new(None));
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
            Arc::clone(&wake_pending),
        );
        #[cfg(not(target_arch = "wasm32"))]
        let threaded_spawn_count = u64::from(matches!(executor, Executor::Threaded(_)));
        Self {
            executor,
            epoch,
            virtual_clock,
            refresh_hz,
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
            frame_captures: Vec::new(),
            drained_z_slots: Vec::new(),
            contents: Vec::new(),
            prev_contents: FxHashMap::default(),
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
            base_stream_rev: 0,
            manual_active: false,
            #[cfg(not(target_arch = "wasm32"))]
            host_waker,
            #[cfg(not(target_arch = "wasm32"))]
            wake_pending,
            #[cfg(not(target_arch = "wasm32"))]
            threaded_spawn_count,
            gauge: BridgeGauge::default(),
        }
    }

    fn build_config(refresh_hz: f64, virtual_clock: bool) -> PresenterConfig {
        let cfg = PresenterConfig::default().with_refresh_hz(refresh_hz);
        if virtual_clock {
            cfg.with_present_lead_s(0.0)
        } else {
            cfg
        }
    }

    fn spawn_executor(
        cfg: PresenterConfig,
        viewport: PresentRect,
        dpi_scale: f32,
        prefer_threaded: bool,
        epoch: Instant,
        #[cfg(not(target_arch = "wasm32"))] host_waker: Arc<Mutex<Option<rune_core::Waker>>>,
        #[cfg(not(target_arch = "wasm32"))] wake_pending: Arc<AtomicBool>,
    ) -> Executor {
        #[cfg(not(target_arch = "wasm32"))]
        if prefer_threaded {
            let observer: super::threaded::FrameObserver = Box::new(move |_frame| {
                if wake_pending.load(Ordering::Acquire) {
                    return;
                }
                let cb = host_waker.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if let Some(w) = cb
                    && !wake_pending.swap(true, Ordering::AcqRel)
                {
                    w();
                }
            });
            if let Ok(threaded) = ThreadedPresenter::spawn_with(
                cfg,
                viewport,
                dpi_scale,
                ThreadedPacing::DisplayClock { epoch },
                Some(observer),
            ) {
                return Executor::Threaded(threaded);
            }
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (prefer_threaded, epoch);
        Executor::Inline(Box::new(InlinePresenter::with_cpu_timing(
            cfg, viewport, dpi_scale,
        )))
    }

    /// Monotonic epoch used to convert host [`Instant`]s to presenter seconds.
    #[doc(hidden)]
    #[inline]
    pub fn epoch(&self) -> Instant {
        self.epoch
    }

    /// Number of times a native `ThreadedPresenter` worker thread was spawned (tests only).
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn threaded_spawn_count(&self) -> u64 {
        self.threaded_spawn_count
    }

    /// Forces the native worker channel closed to test dead-worker inline recovery (tests only).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn shutdown_worker_for_test(&mut self) {
        if let Executor::Threaded(t) = &mut self.executor {
            t.shutdown();
        }
    }

    /// Converts a monotonic host [`Instant`] to seconds since [`Self::epoch`].
    #[inline]
    pub fn secs_for_instant(&self, at: Instant) -> f64 {
        at.saturating_duration_since(self.epoch).as_secs_f64()
    }

    /// Returns `true` when backed by the native dedicated-thread `ThreadedPresenter`.
    #[inline]
    pub fn is_threaded(&self) -> bool {
        match &self.executor {
            Executor::Inline(_) => false,
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(_) => true,
        }
    }

    /// Background presenter thread wakeup count (`0` for `InlinePresenter`).
    #[inline]
    pub fn worker_wakeups(&self) -> u64 {
        match &self.executor {
            Executor::Inline(_) => 0,
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => t.worker_wakeups(),
        }
    }

    /// Number of currently pinned resource lifetime fences inside the executor.
    #[inline]
    pub(super) fn active_fence_count(&self) -> usize {
        match &self.executor {
            Executor::Inline(p) => p.active_fence_count(),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => t.active_fence_count(),
        }
    }

    /// Returns `true` while any eligible retained layer is live (or manually driven).
    #[inline]
    pub fn has_active_layers(&self) -> bool {
        !self.contents.is_empty() || self.manual_active
    }

    /// Returns `true` when retained presentation is actively animating, dirty/uncomposited,
    /// awaiting a snapshot/base-stream composite, mid-capture, or manually driven.
    #[inline]
    pub fn has_busy_layers(&self) -> bool {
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

    /// Returns `true` when `id` was already captured (eligible or fallback) earlier in this build.
    #[inline]
    pub fn has_captured_id(&self, id: RetainedLayerId) -> bool {
        self.frame_captures.iter().any(|c| match c {
            CapturedLayer::Eligible { spec, .. } => spec.id == id,
            CapturedLayer::Fallback { id: fid, .. } => *fid == id,
        })
    }

    /// Computes the live pose to preserve when `spec.id` falls back to standard paint.
    pub fn fallback_pose_for(&self, spec: &RetainedLayerSpec) -> FallbackPose {
        let base_scroll = self
            .contents
            .iter()
            .find(|c| c.layer_id == spec.id)
            .or_else(|| self.prev_contents.get(&spec.id))
            .map(|c| c.base_scroll_offset)
            .unwrap_or_else(|| spec.scroll.map_or(Vec2::ZERO, |sc| sc.initial_offset));
        if let Some(frame) = self.latest_frame()
            && let Some(sample) = frame.layer(spec.id)
        {
            return FallbackPose {
                translation: sample.snapped_translation,
                opacity: sample.opacity,
                scroll_delta: Vec2::new(
                    sample.snapped_scroll_offset.x - base_scroll.x,
                    sample.snapped_scroll_offset.y - base_scroll.y,
                ),
                force_isolated: spec.force_isolated
                    || matches!(sample.compositing, CompositingMode::IsolatedGroup { .. }),
            };
        }
        if let Some(prev) = self.last_fallback_poses.get(&spec.id).copied() {
            return FallbackPose {
                translation: spec.translation,
                opacity: spec.opacity,
                scroll_delta: prev.scroll_delta,
                force_isolated: spec.force_isolated || spec.opacity < 1.0 - 1e-4,
            };
        }
        FallbackPose {
            translation: spec.translation,
            opacity: spec.opacity,
            scroll_delta: Vec2::ZERO,
            force_isolated: spec.force_isolated || spec.opacity < 1.0 - 1e-4,
        }
    }

    /// Returns `true` when any host drawable submission is still awaiting scanout confirmation.
    #[inline]
    pub fn has_pending_confirmations(&self) -> bool {
        self.pending_present
            .iter()
            .any(|p| p.drawable_seq.is_some())
    }

    /// Copies waiting host drawable sequences into `out` (used by Windows DXGI polling).
    #[cfg(target_os = "windows")]
    pub fn extend_waiting_drawables(&self, out: &mut Vec<u64>) {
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
    pub fn clear_pending_confirmations(&mut self) {
        self.pending_present.clear();
    }

    /// Bitmask of glyph atlas pages sampled across all live retained layer slices.
    #[inline]
    pub fn pinned_glyph_pages(&self) -> u32 {
        self.glyph_pages
    }

    /// Returns `true` when a retained capture drained instances strictly inside an ancestor layer
    /// opened at `layer_start` during the current `build()`.
    #[inline]
    pub fn drained_after(&self, layer_start: usize) -> bool {
        self.drained_z_slots.iter().any(|&slot| slot > layer_start)
    }

    /// Returns `true` when the presenter still has active spring motion or unclamped scroll momentum.
    #[inline]
    pub fn is_animating(&self) -> bool {
        match &self.executor {
            Executor::Inline(p) => !p.is_idle(),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => !t.is_idle() || self.has_uncomposited_frame(),
        }
    }

    /// Returns `true` when the presenter has published a newer `PresentedFrame` than the one last
    /// composited into `RuntimeCore::instances`.
    #[inline]
    pub fn has_uncomposited_frame(&self) -> bool {
        self.has_base_stream
            && !self.contents.is_empty()
            && self
                .latest_frame()
                .is_some_and(|f| Some(f.frame_id) != self.last_composited_frame_id)
    }

    /// Next required host wake deadline, or `None` when settled (zero idle wakeups).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn next_wake_deadline(&self) -> Option<Instant> {
        match &self.executor {
            Executor::Inline(p) => {
                let due_s = p.next_wake_time()?;
                if !due_s.is_finite() || due_s < 0.0 {
                    return Some(self.epoch);
                }
                self.epoch.checked_add(Duration::from_secs_f64(due_s))
            }
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(_) => None,
        }
    }

    /// Installs the native window host's waker in place inside the shared `Mutex` slot without
    /// destroying or respawning an already-running `ThreadedPresenter`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn attach_host_waker(&mut self, waker: &rune_core::Waker) {
        let mut slot = self.host_waker.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(Arc::clone(waker));
            self.wake_pending.store(false, Ordering::Release);
        }
    }

    /// Updates observed display refresh rate (`hz`) for future snapshots/rebuilds.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn set_refresh_hz(&mut self, hz: f64) {
        if hz.is_finite() && hz > 0.0 && (hz - self.refresh_hz).abs() > 0.5 {
            self.refresh_hz = hz.clamp(1.0, 1000.0);
        }
    }

    /// Checks whether the native swap-chain configure generation changed and invalidates the
    /// presenter surface generation when it did.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn sync_surface_swap_gen(&mut self, swap_gen: u64) {
        if let Some(prev) = self.last_surface_swap_gen
            && prev != swap_gen
        {
            self.notify_surface_changed();
        }
        self.last_surface_swap_gen = Some(swap_gen);
    }

    /// Invalidates the current presentation surface and requests a fresh authoritative snapshot.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn notify_surface_changed(&mut self) {
        self.surface_gen = self.surface_gen.next();
        self.needs_snapshot = true;
        self.pending_present.clear();
        self.last_target_stamped_frame_id = None;
        if self.pose_state.armed_or_pending().is_some() {
            let _ = self.invalidate_pose(PoseRejectReason::SurfaceOrDeviceLost, None, Vec2::ZERO);
        }
        match &mut self.executor {
            Executor::Inline(p) => p.notify_surface_changed(self.surface_gen),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => {
                t.notify_surface_changed(self.surface_gen).ok();
            }
        }
    }

    /// Invalidates the graphics device on GPU loss and requests a fresh authoritative snapshot.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn notify_device_lost(&mut self) {
        self.device_gen = self.device_gen.next();
        self.needs_snapshot = true;
        self.pending_present.clear();
        self.last_target_stamped_frame_id = None;
        if self.pose_state.armed_or_pending().is_some() {
            let _ = self.invalidate_pose(PoseRejectReason::SurfaceOrDeviceLost, None, Vec2::ZERO);
        }
        match &mut self.executor {
            Executor::Inline(p) => p.notify_device_lost(self.device_gen),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => {
                t.notify_device_lost(self.device_gen).ok();
            }
        }
    }

    /// Restores the non-retained base instance, mark, and overlay-hit streams before
    /// `PaintKeep::keep_swap()` so sibling non-retained subtrees keep exact byte-identical ranges.
    pub fn begin_paint(
        &mut self,
        instances: &mut Vec<Instance>,
        marks: &mut Vec<u32>,
        overlay_hits: &mut Vec<[f32; 4]>,
    ) {
        self.open_capture = None;
        self.frame_captures.clear();
        self.drained_z_slots.clear();
        self.built_this_frame = false;
        self.reset_pose_to_full_quiet();
        if self.has_base_stream {
            core::mem::swap(instances, &mut self.base_instances);
            if let Some(base_marks) = self.base_marks.as_mut() {
                core::mem::swap(marks, base_marks);
            }
            core::mem::swap(overlay_hits, &mut self.base_overlay_hits);
            self.has_base_stream = false;
        }
    }

    /// Clears `built_this_frame` and returns whether `build()` already ran and composited this turn.
    #[inline]
    pub fn take_built_this_frame(&mut self) -> bool {
        core::mem::take(&mut self.built_this_frame)
    }

    /// Clears saved base stream when no eligible retained layers remain in the frame.
    #[inline]
    pub fn clear_base_stream(&mut self) {
        self.has_base_stream = false;
        self.base_instances.clear();
        self.base_marks = None;
        self.base_overlay_hits.clear();
        self.base_surface_offsets.clear();
        self.base_shader_offsets.clear();
        self.base_mask_offsets.clear();
        self.shifts.clear();
        self.spliced_captures.clear();
        self.last_composited_frame_id = None;
        self.reset_pose_to_full_quiet();
    }

    /// Looks up a previously captured `RetainedLayerContent` for zero-copy `Arc<[Instance]>` reuse.
    #[inline]
    pub fn prev_content(&self, id: RetainedLayerId) -> Option<&RetainedLayerContent> {
        self.prev_contents.get(&id)
    }

    /// Allocates a fresh monotonic non-zero [`LayerContentKey`].
    #[inline]
    pub fn alloc_content_key(&mut self) -> LayerContentKey {
        let key = self.next_content_key;
        self.next_content_key = key.next();
        key
    }

    /// Ensures `id` has a live generation counter; returns it without bumping while live.
    pub fn target_generation_for(&mut self, id: TargetId) -> TargetGeneration {
        let floor = self.target_gen_floor;
        *self.target_gens.entry(id).or_insert(floor)
    }

    pub(super) fn bump_target_generation(&mut self, id: TargetId) {
        let floor = self.target_gen_floor;
        let entry = self.target_gens.entry(id).or_insert(floor);
        *entry = entry.next();
        if entry.0 == 0 {
            *entry = TargetGeneration(1);
        }
    }

    pub(super) fn layer_generation_for(
        &mut self,
        id: RetainedLayerId,
        bump: bool,
    ) -> TargetGeneration {
        let floor = self.layer_gen_floor;
        let entry = self.layer_gens.entry(id).or_insert(floor);
        if bump {
            *entry = entry.next();
            if entry.0 == 0 {
                *entry = TargetGeneration(1);
            }
        }
        *entry
    }

    /// Switches executor cleanly between `Inline` and native `Threaded` when `prefer_threaded`
    /// changes across committed layers.
    pub(super) fn ensure_executor_mode(&mut self, want_threaded: bool) {
        #[cfg(not(target_arch = "wasm32"))]
        if want_threaded != self.is_threaded() {
            self.rebuild_executor(want_threaded);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = want_threaded;
    }

    /// Degrades a dead/disconnected `ThreadedPresenter` worker back onto a fresh `InlinePresenter`
    /// so drained retained layer instances never render blank.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn fallback_to_inline_executor(&mut self) {
        self.rebuild_executor(false);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn rebuild_executor(&mut self, prefer_threaded: bool) {
        self.shutdown_executor_only();
        let cfg = Self::build_config(self.refresh_hz, self.virtual_clock);
        self.executor = Self::spawn_executor(
            cfg,
            self.viewport,
            self.dpi_scale,
            prefer_threaded,
            self.epoch,
            Arc::clone(&self.host_waker),
            Arc::clone(&self.wake_pending),
        );
        if matches!(self.executor, Executor::Threaded(_)) {
            self.threaded_spawn_count = self.threaded_spawn_count.saturating_add(1);
        }
        self.needs_snapshot = true;
        self.last_composited_frame_id = None;
        self.last_target_stamped_frame_id = None;
        self.pending_present.clear();
    }
}
