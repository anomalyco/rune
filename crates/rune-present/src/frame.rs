//! Sampled [`PresentedFrame`], [`LayerSample`], damage rectangles, cadence percentiles,
//! and shared [`PresenterConfig`].

use rune_motion::Vec2;

use super::geom::{ClampedEdges, PopulatedRange, PrefetchHint, PresentRect};
use super::types::{
    CompositingMode, DEFAULT_CHANNEL_CAPACITY, DEFAULT_HISTORY_CAPACITY, DEFAULT_MAX_CATCHUP_TICKS,
    DEFAULT_MAX_CONFIRM_LAG_S, DEFAULT_MAX_EXTRAPOLATION_S, DEFAULT_MAX_IN_FLIGHT_GPU_FRAMES,
    DeviceGeneration, FrameId, HARD_MAX_EXTRAPOLATION_S, MAX_HISTORY_CAPACITY, ResourceFence,
    RetainedLayerId, SceneGeneration, SnapPolicy, SurfaceGeneration, TargetGeneration, TargetId,
};

/// Number of recent timing samples kept inside [`PresentCadenceStats`] for p50/p99 reporting.
const STAT_WINDOW: usize = 128;

/// Sampled state of one retained 2D layer inside a [`PresentedFrame`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayerSample {
    pub id: RetainedLayerId,
    /// Optional opaque host content identifier for pairing retained GPU textures/draw lists.
    pub content_id: Option<u64>,
    pub local_bounds: PresentRect,
    pub clip_rect: PresentRect,
    pub screen_bounds: PresentRect,
    pub visible_bounds: Option<PresentRect>,
    pub populated_scroll: Option<PopulatedRange>,
    pub translation: Vec2,
    pub snapped_translation: Vec2,
    pub translation_velocity: Vec2,
    pub scroll_offset: Vec2,
    /// Device-scale snapped scroll offset used for content origin and hit-test alignment.
    pub snapped_scroll_offset: Vec2,
    pub scroll_velocity: Vec2,
    pub compositing: CompositingMode,
    pub opacity: f32,
    pub generation: TargetGeneration,
    pub clamped_edges: ClampedEdges,
    pub has_active_motion: bool,
    pub pinned_for_composition: bool,
}

impl LayerSample {
    /// Children inside a retained group ALWAYS paint at their unscaled authored opacity (`1.0`).
    /// Group opacity is applied once when compositing the isolated layer target.
    #[inline]
    pub const fn child_opacity_scale(&self) -> f32 {
        1.0
    }

    /// Returns `true` when this layer must rasterize into an offscreen isolated opacity target.
    #[inline]
    pub fn requires_isolation_target(&self) -> bool {
        matches!(self.compositing, CompositingMode::IsolatedGroup { group_opacity } if group_opacity > 0.0)
    }

    /// Returns `true` when the layer has non-empty clipped bounds and non-zero opacity.
    #[inline]
    pub fn is_visible(&self) -> bool {
        self.visible_bounds.is_some() && self.opacity > 0.0
    }
}

/// One resolved hit-test entry inside [`PresentedFrame::hit_order`] (ordered front-to-back).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HitEntry {
    pub target: TargetId,
    pub layer: RetainedLayerId,
    /// Clipped screen-space rectangle actually visible and hittable on screen.
    pub clipped_rect: PresentRect,
    /// Screen-space origin of the target's unclipped local box, used to map local coordinates.
    pub local_origin: Vec2,
    pub target_generation: TargetGeneration,
    pub layer_generation: TargetGeneration,
    /// Zero-based index of this target inside its layer's ascending `hit_regions` list.
    pub local_idx: u32,
    pub hit_test_invisible: bool,
    pub stationary: bool,
}

/// Why a dirty rectangle was emitted for a [`PresentedFrame`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DamageReason {
    LayerInserted,
    LayerMoved,
    LayerOpacityChanged,
    LayerScrolled,
    LayerContentChanged,
    LayerReordered,
    LayerRemoved,
    FullReset,
}

/// Dirty screen-space rectangle covering old uncovered ink, new ink, or a full reset.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DamageRect {
    pub rect: PresentRect,
    pub reason: DamageReason,
}

/// Whether a frame's display timestamp is predicted at submit time or confirmed by scanout feedback.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TimestampKind {
    Predicted,
    Confirmed,
}

/// Timing metadata carried by every [`PresentedFrame`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameTiming {
    pub sample_time_s: f64,
    /// Predicted scanout target timestamp (defaults to `sample_time_s + present_lead_s` unless
    /// overridden by host feedback such as `FrameEncoded::presents_at()`).
    pub target_present_s: f64,
    pub confirmed_present_s: Option<f64>,
    pub kind: TimestampKind,
}

impl FrameTiming {
    /// Returns the confirmed scanout timestamp when available, otherwise the predicted target.
    #[inline]
    pub fn display_time_s(&self) -> f64 {
        self.confirmed_present_s.unwrap_or(self.target_present_s)
    }
}

/// Lifecycle state of a frame inside the bounded presentation history ring.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FrameStatus {
    /// Submitted with a predicted present timestamp; scanout not yet confirmed.
    Submitted,
    /// Host compositor or display API confirmed actual scanout.
    Confirmed,
    /// Host compositor explicitly discarded or skipped this commit; never eligible for hit-testing.
    Discarded,
}

/// Immutable sampled snapshot of a frame actually submitted/presented to the user.
#[derive(Clone, Debug, PartialEq)]
pub struct PresentedFrame {
    pub frame_id: FrameId,
    pub scene_gen: SceneGeneration,
    pub surface_gen: SurfaceGeneration,
    pub device_gen: DeviceGeneration,
    pub dpi_scale: f32,
    pub viewport: PresentRect,
    pub timing: FrameTiming,
    pub status: FrameStatus,
    /// Sampled layers in back-to-front painter order.
    pub layers: Vec<LayerSample>,
    /// Resolved interactive targets in front-to-back hit order.
    pub hit_order: Vec<HitEntry>,
    /// Dirty rectangles covering uncovered previous ink and new visible ink.
    pub damage: Vec<DamageRect>,
    /// Velocity-projected refill advisories for scrollable layers approaching their edge.
    pub prefetch_hints: Vec<PrefetchHint>,
    /// Resource lifetime tokens referenced by GPU work for this frame.
    pub resource_fences: Vec<ResourceFence>,
    /// `true` when at least one layer still has active spring motion or unclamped scroll momentum.
    pub has_active_motion: bool,
}

impl PresentedFrame {
    #[inline]
    pub fn is_confirmed(&self) -> bool {
        self.status == FrameStatus::Confirmed
    }

    #[inline]
    pub fn is_discarded(&self) -> bool {
        self.status == FrameStatus::Discarded
    }

    #[inline]
    pub fn display_time_s(&self) -> f64 {
        self.timing.display_time_s()
    }

    /// Finds the sampled state of `id` in this frame.
    pub fn layer(&self, id: RetainedLayerId) -> Option<&LayerSample> {
        self.layers.iter().find(|l| l.id == id)
    }

    /// Sum of damage rectangle areas in logical square points.
    pub fn total_damage_area(&self) -> f32 {
        self.damage.iter().map(|d| d.rect.area()).sum()
    }

    /// Approximate heap bytes owned by this frame's `Vec` allocations.
    pub fn approx_heap_bytes(&self) -> usize {
        self.layers.capacity() * core::mem::size_of::<LayerSample>()
            + self.hit_order.capacity() * core::mem::size_of::<HitEntry>()
            + self.damage.capacity() * core::mem::size_of::<DamageRect>()
            + self.prefetch_hints.capacity() * core::mem::size_of::<PrefetchHint>()
            + self.resource_fences.capacity() * core::mem::size_of::<ResourceFence>()
    }
}

/// Bounded ring recording recent scalar timing samples for allocation-free percentile queries.
#[derive(Clone, Debug, PartialEq)]
struct SampleWindow {
    buf: [f64; STAT_WINDOW],
    len: usize,
    head: usize,
}

impl Default for SampleWindow {
    fn default() -> Self {
        Self {
            buf: [0.0; STAT_WINDOW],
            len: 0,
            head: 0,
        }
    }
}

impl SampleWindow {
    fn push(&mut self, sample: f64) {
        if !sample.is_finite() || sample < 0.0 {
            return;
        }
        self.buf[self.head] = sample;
        self.head = (self.head + 1) % STAT_WINDOW;
        if self.len < STAT_WINDOW {
            self.len += 1;
        }
    }

    fn percentile(&self, p: f64) -> Option<f64> {
        if self.len == 0 {
            return None;
        }
        let mut sorted = [0.0f64; STAT_WINDOW];
        sorted[..self.len].copy_from_slice(&self.buf[..self.len]);
        let slice = &mut sorted[..self.len];
        let q = if p.is_finite() {
            p.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let idx = ((((self.len - 1) as f64) * q).round() as usize).min(self.len - 1);
        rune_core::sort::small_sort_unstable_by(slice, |a, b| a.total_cmp(b).is_lt());
        Some(slice[idx])
    }
}

/// Cadence, damage, fallback, and CPU/GPU timing telemetry reported by a presenter.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PresentCadenceStats {
    pub submitted_frames: u64,
    pub confirmed_frames: u64,
    pub discarded_frames: u64,
    pub missed_deadlines: u64,
    pub wakeups: u64,
    pub patches_applied: u64,
    pub snapshots_applied: u64,
    pub snapshot_recoveries: u64,
    pub coalesced_property_updates: u64,
    pub fallback_layers: u64,
    pub scroll_clamps: u64,
    pub history_evictions: u64,
    pub last_dirty_area: f32,
    pub last_sample_time_s: Option<f64>,
    cpu_ms: SampleWindow,
    gpu_ms: SampleWindow,
    interval_ms: SampleWindow,
}

impl PresentCadenceStats {
    pub(crate) fn record_frame(
        &mut self,
        sample_time_s: f64,
        dirty_area: f32,
        cpu_ms: Option<f64>,
    ) {
        self.submitted_frames = self.submitted_frames.saturating_add(1);
        self.last_dirty_area = dirty_area;
        if let Some(prev) = self.last_sample_time_s {
            let dt_ms = (sample_time_s - prev) * 1000.0;
            if dt_ms.is_finite() && dt_ms > 0.0 {
                self.interval_ms.push(dt_ms);
            }
        }
        self.last_sample_time_s = Some(sample_time_s);
        if let Some(ms) = cpu_ms {
            self.cpu_ms.push(ms);
        }
    }

    /// Records a host-reported GPU execution duration in milliseconds for p50/p99 reporting.
    pub fn record_gpu_ms(&mut self, gpu_ms: f64) {
        self.gpu_ms.push(gpu_ms);
    }

    pub fn cpu_p50_ms(&self) -> Option<f64> {
        self.cpu_ms.percentile(0.50)
    }

    pub fn cpu_p99_ms(&self) -> Option<f64> {
        self.cpu_ms.percentile(0.99)
    }

    pub fn gpu_p50_ms(&self) -> Option<f64> {
        self.gpu_ms.percentile(0.50)
    }

    pub fn gpu_p99_ms(&self) -> Option<f64> {
        self.gpu_ms.percentile(0.99)
    }

    pub fn interval_p50_ms(&self) -> Option<f64> {
        self.interval_ms.percentile(0.50)
    }

    pub fn interval_p99_ms(&self) -> Option<f64> {
        self.interval_ms.percentile(0.99)
    }
}

/// Configuration shared identically by [`crate::InlinePresenter`] and
/// native `ThreadedPresenter`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PresenterConfig {
    /// Display refresh interval in seconds (defaults to 1/120 s).
    pub frame_interval_s: f64,
    /// Default predicted lead from `sample_time_s` to `target_present_s` when no explicit host
    /// scanout deadline is supplied (`None` defaults to `frame_interval_s`).
    pub present_lead_s: Option<f64>,
    /// Number of recent [`PresentedFrame`]s kept for exact pointer hit-testing (clamped `1..=64`).
    pub history_capacity: usize,
    /// Maximum time (seconds) to prefer an older `Confirmed` frame when a newer `Submitted` frame
    /// is already at or past its predicted scanout deadline without being discarded.
    pub max_confirm_lag_s: f64,
    /// Maximum unconfirmed GPU frames whose [`ResourceFence`] tokens stay pinned simultaneously.
    /// Decoupled from `history_capacity` so idle hit-test history never pins removed GPU textures.
    pub max_in_flight_gpu_frames: usize,
    /// Maximum extrapolation window (seconds) for captured continuous gestures (clamped `<= 0.032`).
    pub max_extrapolation_s: f64,
    /// Velocity lookahead horizon (seconds) for scroll [`PrefetchHint`]s.
    pub prefetch_refill_s: f32,
    /// Device-scale translation and settled-scroll snapping rule.
    pub snap_policy: SnapPolicy,
    /// Maximum incremental `ScenePatch` messages buffered before requesting a full snapshot.
    pub channel_capacity: usize,
    /// Maximum ticks stepped in a single `advance_to` call before jumping to target time.
    pub max_catchup_ticks: usize,
}

impl Default for PresenterConfig {
    fn default() -> Self {
        Self {
            frame_interval_s: 1.0 / 120.0,
            present_lead_s: None,
            history_capacity: DEFAULT_HISTORY_CAPACITY,
            max_confirm_lag_s: DEFAULT_MAX_CONFIRM_LAG_S,
            max_in_flight_gpu_frames: DEFAULT_MAX_IN_FLIGHT_GPU_FRAMES,
            max_extrapolation_s: DEFAULT_MAX_EXTRAPOLATION_S,
            prefetch_refill_s: 0.050,
            snap_policy: SnapPolicy::WholeDevicePixelWhenSettled,
            channel_capacity: DEFAULT_CHANNEL_CAPACITY,
            max_catchup_ticks: DEFAULT_MAX_CATCHUP_TICKS,
        }
    }
}

impl PresenterConfig {
    /// Targets `hz` refreshes per second.
    pub fn with_refresh_hz(mut self, hz: f64) -> Self {
        if hz.is_finite() && hz > 0.0 {
            self.frame_interval_s = (1.0 / hz).clamp(1.0 / 1000.0, 1.0);
        }
        self
    }

    /// Overrides the default predicted scanout lead (`target_present_s - sample_time_s`).
    pub fn with_present_lead_s(mut self, seconds: f64) -> Self {
        self.present_lead_s = Some(if seconds.is_finite() {
            seconds.clamp(0.0, 1.0)
        } else {
            0.0
        });
        self
    }

    pub fn with_history_capacity(mut self, capacity: usize) -> Self {
        self.history_capacity = capacity.clamp(1, MAX_HISTORY_CAPACITY);
        self
    }

    pub fn with_max_confirm_lag_s(mut self, seconds: f64) -> Self {
        self.max_confirm_lag_s = if seconds.is_finite() {
            seconds.clamp(0.0, 5.0)
        } else {
            0.0
        };
        self
    }

    pub fn with_max_in_flight_gpu_frames(mut self, count: usize) -> Self {
        self.max_in_flight_gpu_frames = count.clamp(1, MAX_HISTORY_CAPACITY);
        self
    }

    pub fn with_max_extrapolation_s(mut self, seconds: f64) -> Self {
        self.max_extrapolation_s = if seconds.is_finite() {
            seconds.clamp(0.0, HARD_MAX_EXTRAPOLATION_S)
        } else {
            0.0
        };
        self
    }

    pub fn with_prefetch_refill_s(mut self, seconds: f32) -> Self {
        self.prefetch_refill_s = if seconds.is_finite() {
            seconds.max(0.0)
        } else {
            0.0
        };
        self
    }

    pub const fn with_snap_policy(mut self, policy: SnapPolicy) -> Self {
        self.snap_policy = policy;
        self
    }

    pub fn with_channel_capacity(mut self, capacity: usize) -> Self {
        self.channel_capacity = capacity.max(1);
        self
    }

    pub fn with_max_catchup_ticks(mut self, ticks: usize) -> Self {
        self.max_catchup_ticks = ticks.max(1);
        self
    }

    #[inline]
    pub(crate) fn safe_interval_s(&self) -> f64 {
        if self.frame_interval_s.is_finite() && self.frame_interval_s > 0.0 {
            self.frame_interval_s.clamp(1.0 / 1000.0, 1.0)
        } else {
            1.0 / 120.0
        }
    }

    #[inline]
    pub(crate) fn safe_present_lead_s(&self) -> f64 {
        match self.present_lead_s {
            Some(lead) if lead.is_finite() => lead.clamp(0.0, 1.0),
            _ => self.safe_interval_s(),
        }
    }

    #[inline]
    pub(crate) fn safe_history_capacity(&self) -> usize {
        self.history_capacity.clamp(1, MAX_HISTORY_CAPACITY)
    }

    #[inline]
    pub(crate) fn safe_max_confirm_lag_s(&self) -> f64 {
        if self.max_confirm_lag_s.is_finite() {
            self.max_confirm_lag_s.clamp(0.0, 5.0)
        } else {
            DEFAULT_MAX_CONFIRM_LAG_S
        }
    }

    #[inline]
    pub(crate) fn safe_max_in_flight_gpu_frames(&self) -> usize {
        self.max_in_flight_gpu_frames.clamp(1, MAX_HISTORY_CAPACITY)
    }

    #[inline]
    pub(crate) fn safe_max_extrapolation_s(&self) -> f64 {
        if self.max_extrapolation_s.is_finite() {
            self.max_extrapolation_s
                .clamp(0.0, HARD_MAX_EXTRAPOLATION_S)
        } else {
            0.0
        }
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(core::mem::size_of::<RetainedLayerId>() == 8);
    assert!(core::mem::size_of::<TargetId>() == 8);
    assert!(core::mem::size_of::<TargetGeneration>() == 4);
    assert!(core::mem::size_of::<FrameId>() == 8);
    assert!(core::mem::size_of::<PresentRect>() == 16);
    assert!(core::mem::size_of::<PopulatedRange>() == 16);
    assert!(core::mem::size_of::<DamageRect>() == 20);
    assert!(core::mem::size_of::<FrameTiming>() <= 40);
    assert!(core::mem::size_of::<HitEntry>() <= 56);
    assert!(core::mem::size_of::<LayerSample>() <= 192);
};
