//! Strictly lazy per-window bridge wiring [`InlinePresenter`] / native [`ThreadedPresenter`]
//! into `RuntimeCore` paint, composition, host scanout feedback, and `PresentedFrame` hit-testing.
//!
//! When a window contains zero opt-in retained layers, `PaintState::present` stays `None`:
//! 0 heap allocations, 0 background threads, 0 wakeups, and 0 frame-time cost.

use std::collections::VecDeque;
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rune_motion::{NodeId, Vec2};
use rune_paint::Instance;
use rustc_hash::FxHashMap;

use super::composite::CompositeShifts;
use super::content::{LayerContentKey, RetainedLayerContent, RetainedLayerSpec};
use super::feedback::PresenterFeedback;
use super::frame::PresenterConfig;
use super::geom::{PopulatedRange, PresentRect};
use super::inline::InlinePresenter;
use super::registry::TargetRegistry;
#[cfg(not(target_arch = "wasm32"))]
use super::threaded::{ThreadedPacing, ThreadedPresenter};
use super::types::{
    DeviceGeneration, FallbackReason, FrameId, HitRegion, LayerTraits, ResourceFence,
    RetainedLayerId, SceneGeneration, SurfaceGeneration, TargetGeneration, TargetId,
    sanitize_scale,
};
use crate::time::Instant;

mod commit;
mod host_hit;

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

/// Snapshot of the last committed per-layer properties used to emit minimal incremental patches
/// without restarting active springs on unrelated view rebuilds.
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
    populated: Option<PopulatedRange>,
    has_scroll: bool,
    last_scroll_impulse_seq: Option<u64>,
    resource_fences: Vec<ResourceFence>,
    hit_regions: Vec<HitRegion>,
}

/// Active per-frame paint capture opened when entering an eligible `El::retained_layer` node.
#[derive(Clone, Debug)]
pub(crate) struct OpenRetainedCapture {
    pub(crate) node_index: usize,
    pub(crate) root_node: NodeId,
    pub(crate) spec: RetainedLayerSpec,
    pub(crate) layer_depth: usize,
    pub(crate) inst_start: usize,
    pub(crate) surface_start: usize,
    pub(crate) hit_start: usize,
    pub(crate) overlay_start: usize,
    pub(crate) shader_start: usize,
    pub(crate) mask_start: usize,
    pub(crate) material_start: usize,
    pub(crate) base_bounds: PresentRect,
    pub(crate) base_clip: PresentRect,
    pub(crate) outer_clip_px: [f32; 4],
    pub(crate) dpi_scale: f32,
    pub(crate) early_traits: LayerTraits,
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
pub(crate) enum CapturedLayer {
    Eligible {
        spec: RetainedLayerSpec,
        content: RetainedLayerContent,
    },
    Fallback {
        id: RetainedLayerId,
        traits: LayerTraits,
        reason: FallbackReason,
    },
}

/// Borrowed or shared handle to the live [`TargetRegistry`] paired with a selected frame.
pub(crate) enum SelectedTargets<'a> {
    Borrowed(&'a TargetRegistry),
    #[cfg(not(target_arch = "wasm32"))]
    Shared(Arc<TargetRegistry>),
}

impl SelectedTargets<'_> {
    #[inline]
    pub(crate) fn as_ref(&self) -> &TargetRegistry {
        match self {
            Self::Borrowed(r) => r,
            #[cfg(not(target_arch = "wasm32"))]
            Self::Shared(arc) => arc,
        }
    }
}

/// Lazy per-window controller connecting Rune's paint stream, window host scanout feedback, and
/// pointer hit-testing to `InlinePresenter` or native `ThreadedPresenter`.
pub(crate) struct PresentBridge {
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
    last_surface_swap_gen: Option<u64>,
    last_composited_frame_id: Option<FrameId>,
    built_this_frame: bool,
    has_base_stream: bool,
    /// Open capture stack slot (at most one: nested retained layers fall back cleanly).
    pub(crate) open_capture: Option<OpenRetainedCapture>,
    /// Per-build scratch of captured eligible + fallback layers.
    pub(crate) frame_captures: Vec<CapturedLayer>,
    /// Lowest `inst_start` drained during the current `build()`, preventing enclosing ancestor
    /// opacity layers from folding empty before retained slices are spliced back in.
    pub(crate) drained_z_slots: Vec<usize>,
    /// Retained content entries backing the currently live eligible layers.
    pub(crate) contents: Vec<RetainedLayerContent>,
    /// Cached prior `Arc<[Instance]>` by layer id for zero-copy reuse on unchanged content.
    prev_contents: FxHashMap<RetainedLayerId, RetainedLayerContent>,
    /// Monotonic generation counters per retained layer id (survives remove + re-insert).
    layer_gens: FxHashMap<RetainedLayerId, TargetGeneration>,
    /// Monotonic generation counters per hit target id (survives remove + re-insert).
    target_gens: FxHashMap<TargetId, TargetGeneration>,
    /// Last committed specs for minimal incremental `ScenePatch` diffing.
    committed: FxHashMap<RetainedLayerId, CommittedLayerMeta>,
    /// Last committed back-to-front painter order of eligible retained layer ids.
    committed_order: Vec<RetainedLayerId>,
    /// Non-retained base instance stream saved for presenter-only re-composition and `PaintKeep`
    /// restoration at the start of the next `build()`.
    pub(crate) base_instances: Vec<Instance>,
    /// Non-retained base mark words when `RuntimeCore::track_marks` is active.
    pub(crate) base_marks: Option<Vec<u32>>,
    /// Base `SurfaceDraw::before_instance` offsets before retained splicing.
    pub(crate) base_surface_offsets: Vec<u32>,
    /// Base `ElementShaderDraw::layer_instance` offsets before retained splicing.
    pub(crate) base_shader_offsets: Vec<u32>,
    /// Base `LayerMaskDraw::layer_instance` offsets before retained splicing.
    pub(crate) base_mask_offsets: Vec<u32>,
    /// Scratch shift table reused across composites.
    pub(crate) shifts: CompositeShifts,
    /// Bounded FIFO correlating host drawable sequences with presenter `FrameId`s.
    pending_present: VecDeque<PendingHostFrame>,
    /// Fallback rejections emitted before a layer ever entered the presenter.
    local_feedback: VecDeque<PresenterFeedback>,
    /// Cached bitmask of glyph atlas pages referenced across all live retained layers.
    glyph_pages: u32,
    /// Whether this bridge has been manually driven outside `El::retained_layer`.
    manual_active: bool,
    /// Optional host waker attached once for native `ThreadedPresenter` background notifications.
    #[cfg(not(target_arch = "wasm32"))]
    host_waker: Option<crate::runtime::Waker>,
    /// Coalescing flag preventing repeated worker wakes from flooding the host event loop.
    #[cfg(not(target_arch = "wasm32"))]
    wake_pending: Arc<AtomicBool>,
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
    pub(crate) fn new(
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
        let wake_pending = Arc::new(AtomicBool::new(false));
        let executor = Self::spawn_executor(
            cfg,
            viewport,
            scale,
            prefer_threaded,
            epoch,
            #[cfg(not(target_arch = "wasm32"))]
            None,
            #[cfg(not(target_arch = "wasm32"))]
            Arc::clone(&wake_pending),
        );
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
            built_this_frame: false,
            has_base_stream: false,
            open_capture: None,
            frame_captures: Vec::new(),
            drained_z_slots: Vec::new(),
            contents: Vec::new(),
            prev_contents: FxHashMap::default(),
            layer_gens: FxHashMap::default(),
            target_gens: FxHashMap::default(),
            committed: FxHashMap::default(),
            committed_order: Vec::new(),
            base_instances: Vec::new(),
            base_marks: None,
            base_surface_offsets: Vec::new(),
            base_shader_offsets: Vec::new(),
            base_mask_offsets: Vec::new(),
            shifts: CompositeShifts::default(),
            pending_present: VecDeque::new(),
            local_feedback: VecDeque::new(),
            glyph_pages: 0,
            manual_active: false,
            #[cfg(not(target_arch = "wasm32"))]
            host_waker: None,
            #[cfg(not(target_arch = "wasm32"))]
            wake_pending,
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
        #[cfg(not(target_arch = "wasm32"))] waker: Option<crate::runtime::Waker>,
        #[cfg(not(target_arch = "wasm32"))] wake_pending: Arc<AtomicBool>,
    ) -> Executor {
        #[cfg(not(target_arch = "wasm32"))]
        if prefer_threaded {
            let observer = waker.map(|w| -> super::threaded::FrameObserver {
                Box::new(move |_frame| {
                    if !wake_pending.swap(true, Ordering::AcqRel) {
                        w();
                    }
                })
            });
            if let Ok(threaded) = ThreadedPresenter::spawn_with(
                cfg,
                viewport,
                dpi_scale,
                ThreadedPacing::DisplayClock { epoch },
                observer,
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
    #[cfg(test)]
    #[inline]
    pub(crate) fn epoch(&self) -> Instant {
        self.epoch
    }

    /// Converts a monotonic host [`Instant`] to seconds since [`Self::epoch`].
    #[inline]
    pub(crate) fn secs_for_instant(&self, at: Instant) -> f64 {
        at.saturating_duration_since(self.epoch).as_secs_f64()
    }

    /// Returns `true` when backed by the native dedicated-thread `ThreadedPresenter`.
    #[inline]
    pub(crate) fn is_threaded(&self) -> bool {
        match &self.executor {
            Executor::Inline(_) => false,
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(_) => true,
        }
    }

    /// Background presenter thread wakeup count (`0` for `InlinePresenter`).
    #[inline]
    pub(crate) fn worker_wakeups(&self) -> u64 {
        match &self.executor {
            Executor::Inline(_) => 0,
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => t.worker_wakeups(),
        }
    }

    /// Returns `true` while any eligible retained layer is live (or manually driven).
    #[inline]
    pub(crate) fn has_active_layers(&self) -> bool {
        !self.contents.is_empty() || self.manual_active
    }

    /// Returns `true` when any host drawable submission is still awaiting scanout confirmation.
    #[inline]
    pub(crate) fn has_pending_confirmations(&self) -> bool {
        self.pending_present
            .iter()
            .any(|p| p.drawable_seq.is_some())
    }

    /// Copies waiting host drawable sequences into `out` (used by Windows DXGI polling).
    #[cfg(target_os = "windows")]
    pub(crate) fn extend_waiting_drawables(&self, out: &mut Vec<u64>) {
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
    pub(crate) fn clear_pending_confirmations(&mut self) {
        self.pending_present.clear();
    }

    /// Bitmask of glyph atlas pages sampled across all live retained layer slices.
    #[inline]
    pub(crate) fn pinned_glyph_pages(&self) -> u32 {
        self.glyph_pages
    }

    /// Returns `true` when a retained capture drained instances strictly inside an ancestor layer
    /// opened at `layer_start` during the current `build()`.
    #[inline]
    pub(crate) fn drained_after(&self, layer_start: usize) -> bool {
        self.drained_z_slots.iter().any(|&slot| slot > layer_start)
    }

    /// Returns `true` when the presenter still has active spring motion or unclamped scroll momentum.
    #[inline]
    pub(crate) fn is_animating(&self) -> bool {
        match &self.executor {
            Executor::Inline(p) => !p.is_idle(),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => !t.is_idle() || self.has_uncomposited_frame(),
        }
    }

    /// Returns `true` when the presenter has published a newer `PresentedFrame` than the one last
    /// composited into `RuntimeCore::instances`.
    #[inline]
    pub(crate) fn has_uncomposited_frame(&self) -> bool {
        self.latest_frame()
            .is_some_and(|f| Some(f.frame_id) != self.last_composited_frame_id)
    }

    /// Next required host wake deadline, or `None` when settled (zero idle wakeups).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn next_wake_deadline(&self) -> Option<Instant> {
        match &self.executor {
            Executor::Inline(p) => {
                let due_s = p.next_wake_time()?;
                if !due_s.is_finite() || due_s < 0.0 {
                    return Some(self.epoch);
                }
                self.epoch.checked_add(Duration::from_secs_f64(due_s))
            }
            // ThreadedPresenter sleeps on its own Condvar and pushes a coalesced wake through
            // `host_waker` only while motion is actively producing new frames.
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(_) => None,
        }
    }

    /// Binds the native window host's waker once so a `ThreadedPresenter` background frame wakes
    /// the event loop (coalesced via `AtomicBool`).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn attach_host_waker(&mut self, waker: &crate::runtime::Waker) {
        if self.host_waker.is_some() {
            return;
        }
        self.host_waker = Some(Arc::clone(waker));
        if matches!(self.executor, Executor::Threaded(_)) {
            self.rebuild_executor(true);
        }
    }

    /// Updates observed display refresh rate (`hz`) for future snapshots/rebuilds.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn set_refresh_hz(&mut self, hz: f64) {
        if hz.is_finite() && hz > 0.0 && (hz - self.refresh_hz).abs() > 0.5 {
            self.refresh_hz = hz.clamp(1.0, 1000.0);
        }
    }

    /// Checks whether the native swap-chain configure generation changed and invalidates the
    /// presenter surface generation when it did.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn sync_surface_swap_gen(&mut self, swap_gen: u64) {
        if let Some(prev) = self.last_surface_swap_gen
            && prev != swap_gen
        {
            self.notify_surface_changed();
        }
        self.last_surface_swap_gen = Some(swap_gen);
    }

    /// Invalidates the current presentation surface and requests a fresh authoritative snapshot.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn notify_surface_changed(&mut self) {
        self.surface_gen = self.surface_gen.next();
        self.needs_snapshot = true;
        self.pending_present.clear();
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
    pub(crate) fn notify_device_lost(&mut self) {
        self.device_gen = self.device_gen.next();
        self.needs_snapshot = true;
        self.pending_present.clear();
        match &mut self.executor {
            Executor::Inline(p) => p.notify_device_lost(self.device_gen),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => {
                t.notify_device_lost(self.device_gen).ok();
            }
        }
    }

    /// Restores the non-retained base instance stream before `PaintKeep::keep_swap()` so sibling
    /// non-retained subtrees keep exact byte-identical `PaintRec` instance ranges across frames.
    pub(crate) fn begin_paint(&mut self, instances: &mut Vec<Instance>, marks: &mut Vec<u32>) {
        self.open_capture = None;
        self.frame_captures.clear();
        self.drained_z_slots.clear();
        self.built_this_frame = false;
        if self.has_base_stream {
            core::mem::swap(instances, &mut self.base_instances);
            if let Some(base_marks) = self.base_marks.as_mut() {
                core::mem::swap(marks, base_marks);
            }
            self.has_base_stream = false;
        }
    }

    /// Clears `built_this_frame` and returns whether `build()` already ran and composited this turn.
    #[inline]
    pub(crate) fn take_built_this_frame(&mut self) -> bool {
        core::mem::take(&mut self.built_this_frame)
    }

    /// Looks up a previously captured `RetainedLayerContent` for zero-copy `Arc<[Instance]>` reuse.
    #[inline]
    pub(crate) fn prev_content(&self, id: RetainedLayerId) -> Option<&RetainedLayerContent> {
        self.prev_contents.get(&id)
    }

    /// Allocates a fresh monotonic non-zero [`LayerContentKey`].
    #[inline]
    pub(crate) fn alloc_content_key(&mut self) -> LayerContentKey {
        let key = self.next_content_key;
        self.next_content_key = key.next();
        key
    }

    /// Ensures `id` has a live generation counter; returns it without bumping while live.
    pub(crate) fn target_generation_for(&mut self, id: TargetId) -> TargetGeneration {
        *self.target_gens.entry(id).or_insert(TargetGeneration(1))
    }

    fn bump_target_generation(&mut self, id: TargetId) {
        let entry = self.target_gens.entry(id).or_insert(TargetGeneration(1));
        *entry = entry.next();
        if entry.0 == 0 {
            *entry = TargetGeneration(1);
        }
    }

    fn layer_generation_for(&mut self, id: RetainedLayerId, bump: bool) -> TargetGeneration {
        let entry = self.layer_gens.entry(id).or_insert(TargetGeneration(1));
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
    fn ensure_executor_mode(&mut self, want_threaded: bool) {
        #[cfg(not(target_arch = "wasm32"))]
        if want_threaded != self.is_threaded() {
            self.rebuild_executor(want_threaded);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = want_threaded;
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
            self.host_waker.clone(),
            Arc::clone(&self.wake_pending),
        );
        self.needs_snapshot = true;
        self.last_composited_frame_id = None;
        self.pending_present.clear();
    }
}
