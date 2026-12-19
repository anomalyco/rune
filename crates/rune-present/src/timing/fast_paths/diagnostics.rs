//! Cumulative paint-keep, pose-only scroll, and display-link pacing fast-path snapshots carried
//! optionally on [`super::FrameFastPaths`].

/// Reason a retained tree node missed paint-keep reuse during paint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PaintKeepMissReason {
    FirstPaint = 0,
    TreeChanged = 1,
    StyleChanged = 2,
    LayoutChanged = 3,
    ClipChanged = 4,
    OpacityOrTransform = 5,
    TextOrSelection = 6,
    ImageOrMedia = 7,
    EffectOrLayer = 8,
    ScrollShiftBlocked = 9,
    SubpixelShift = 10,
    ParentDirty = 11,
    MotionActive = 12,
    CacheEvicted = 13,
    Other = 14,
    LiveBinding = 15,
    LiftedAncestor = 16,
    NoPrevKey = 17,
    KeepDisabled = 18,
}

impl PaintKeepMissReason {
    /// Total number of distinct [`PaintKeepMissReason`] variants.
    pub const COUNT: usize = 19;

    /// All [`PaintKeepMissReason`] variants in discriminant order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::FirstPaint,
        Self::TreeChanged,
        Self::StyleChanged,
        Self::LayoutChanged,
        Self::ClipChanged,
        Self::OpacityOrTransform,
        Self::TextOrSelection,
        Self::ImageOrMedia,
        Self::EffectOrLayer,
        Self::ScrollShiftBlocked,
        Self::SubpixelShift,
        Self::ParentDirty,
        Self::MotionActive,
        Self::CacheEvicted,
        Self::Other,
        Self::LiveBinding,
        Self::LiftedAncestor,
        Self::NoPrevKey,
        Self::KeepDisabled,
    ];

    /// Stable snake_case identifier for diagnostics and telemetry exports.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FirstPaint => "first_paint",
            Self::TreeChanged => "tree_changed",
            Self::StyleChanged => "style_changed",
            Self::LayoutChanged => "layout_changed",
            Self::ClipChanged => "clip_changed",
            Self::OpacityOrTransform => "opacity_or_transform",
            Self::TextOrSelection => "text_or_selection",
            Self::ImageOrMedia => "image_or_media",
            Self::EffectOrLayer => "effect_or_layer",
            Self::ScrollShiftBlocked => "scroll_shift_blocked",
            Self::SubpixelShift => "subpixel_shift",
            Self::ParentDirty => "parent_dirty",
            Self::MotionActive => "motion_active",
            Self::CacheEvicted => "cache_evicted",
            Self::Other => "other",
            Self::LiveBinding => "live_binding",
            Self::LiftedAncestor => "lifted_ancestor",
            Self::NoPrevKey => "no_prev_key",
            Self::KeepDisabled => "keep_disabled",
        }
    }
}

/// Cumulative paint-keep hit/miss and frame-build path counters for one runtime producer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PaintKeepFastPathSnapshot {
    producer_id: u64,
    pub frames_built: u64,
    pub double_build_frames: u64,
    pub retained_retry_frames: u64,
    pub idle_skipped_frames: u64,
    pub shape_spliced_frames: u64,
    pub hits: u64,
    pub unshifted_hits: u64,
    pub shifted_hits: u64,
    pub misses: u64,
    pub miss_reasons: [u64; PaintKeepMissReason::COUNT],
}

impl PaintKeepFastPathSnapshot {
    #[inline]
    pub const fn new() -> Self {
        Self {
            producer_id: 0,
            frames_built: 0,
            double_build_frames: 0,
            retained_retry_frames: 0,
            idle_skipped_frames: 0,
            shape_spliced_frames: 0,
            hits: 0,
            unshifted_hits: 0,
            shifted_hits: 0,
            misses: 0,
            miss_reasons: [0; PaintKeepMissReason::COUNT],
        }
    }

    #[inline]
    pub const fn with_producer(mut self, producer_id: u64) -> Self {
        self.producer_id = producer_id;
        self
    }

    #[inline]
    pub const fn producer_id(&self) -> u64 {
        self.producer_id
    }

    #[inline]
    pub fn record_miss(&mut self, reason: PaintKeepMissReason) {
        self.misses = self.misses.saturating_add(1);
        let idx = reason as usize;
        self.miss_reasons[idx] = self.miss_reasons[idx].saturating_add(1);
    }

    #[inline]
    pub const fn is_monotonic_from(&self, prev: &Self) -> bool {
        if self.producer_id != prev.producer_id
            || self.frames_built < prev.frames_built
            || self.double_build_frames < prev.double_build_frames
            || self.retained_retry_frames < prev.retained_retry_frames
            || self.idle_skipped_frames < prev.idle_skipped_frames
            || self.shape_spliced_frames < prev.shape_spliced_frames
            || self.hits < prev.hits
            || self.unshifted_hits < prev.unshifted_hits
            || self.shifted_hits < prev.shifted_hits
            || self.misses < prev.misses
        {
            return false;
        }
        let mut i = 0;
        while i < PaintKeepMissReason::COUNT {
            if self.miss_reasons[i] < prev.miss_reasons[i] {
                return false;
            }
            i += 1;
        }
        true
    }

    #[inline]
    pub const fn checked_delta_since(&self, baseline: &Self) -> Option<Self> {
        if !self.is_monotonic_from(baseline) {
            return None;
        }
        let mut miss_reasons = [0u64; PaintKeepMissReason::COUNT];
        let mut i = 0;
        while i < PaintKeepMissReason::COUNT {
            miss_reasons[i] = self.miss_reasons[i] - baseline.miss_reasons[i];
            i += 1;
        }
        Some(Self {
            producer_id: 0,
            frames_built: self.frames_built - baseline.frames_built,
            double_build_frames: self.double_build_frames - baseline.double_build_frames,
            retained_retry_frames: self.retained_retry_frames - baseline.retained_retry_frames,
            idle_skipped_frames: self.idle_skipped_frames - baseline.idle_skipped_frames,
            shape_spliced_frames: self.shape_spliced_frames - baseline.shape_spliced_frames,
            hits: self.hits - baseline.hits,
            unshifted_hits: self.unshifted_hits - baseline.unshifted_hits,
            shifted_hits: self.shifted_hits - baseline.shifted_hits,
            misses: self.misses - baseline.misses,
            miss_reasons,
        })
    }
}

/// Cumulative GPU pose-only scroll fast-path snapshot tagged with its owning window producer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PoseFastPathSnapshot {
    producer_id: u64,
    pub telemetry: crate::pose::PoseTelemetry,
}

impl PoseFastPathSnapshot {
    #[inline]
    pub const fn new(producer_id: u64, telemetry: crate::pose::PoseTelemetry) -> Self {
        Self {
            producer_id,
            telemetry,
        }
    }

    #[inline]
    pub const fn with_producer(mut self, producer_id: u64) -> Self {
        self.producer_id = producer_id;
        self
    }

    #[inline]
    pub const fn producer_id(&self) -> u64 {
        self.producer_id
    }

    #[inline]
    pub const fn is_monotonic_from(&self, prev: &Self) -> bool {
        self.producer_id == prev.producer_id && self.telemetry.is_monotonic_from(&prev.telemetry)
    }

    #[inline]
    pub const fn checked_delta_since(&self, baseline: &Self) -> Option<Self> {
        if self.producer_id != baseline.producer_id {
            return None;
        }
        let Some(telemetry) = self.telemetry.checked_delta_since(&baseline.telemetry) else {
            return None;
        };
        Some(Self {
            producer_id: 0,
            telemetry,
        })
    }
}

/// Cumulative display-link pacing, acquire-miss, scanout, and timer-oversleep counters for one
/// window producer (`hw_period_us` and `effective_period_us` are latest observed gauges).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PacingFastPathSnapshot {
    producer_id: u64,
    pub hw_period_us: u32,
    pub effective_period_us: u32,
    pub admitted_tick: u64,
    pub admitted_rested: u64,
    pub admitted_urgent: u64,
    pub admitted_slot_retry: u64,
    pub quiet_unclaimed: u64,
    pub display_link_skips_stale: u64,
    pub display_link_skips_submit_gap: u64,
    pub display_link_skips_target_gap: u64,
    pub display_link_skips_drain: u64,
    pub acquire_misses_timeout: u64,
    pub acquire_misses_slot_busy: u64,
    pub acquire_misses_drawable_nil: u64,
    pub acquire_misses_surface: u64,
    pub scanout_on_time: u64,
    pub scanout_late: u64,
    pub scanout_dropped: u64,
    pub timer_oversleeps_minor: u64,
    pub timer_oversleeps_major: u64,
    pub transactional_presents: u64,
    pub watchdog_rebuilds: u64,
    pub ca_target_phase_shifts: u64,
    pub last_tick_age_us: u32,
    pub last_raw_lead_us: i32,
    pub last_tick_interval_us: u32,
    pub drain_floor_us: u32,
    pub drain_plateau_us: u32,
    pub drain_last_pre_skip_lag_us: u32,
    pub drain_last_post_skip_lag_us: u32,
    pub drain_probes_improved: u64,
    pub drain_probes_unchanged: u64,
    pub drain_probes_inconclusive: u64,
    pub drain_floor_latches: u64,
}

impl PacingFastPathSnapshot {
    #[inline]
    pub const fn new() -> Self {
        Self {
            producer_id: 0,
            hw_period_us: 0,
            effective_period_us: 0,
            admitted_tick: 0,
            admitted_rested: 0,
            admitted_urgent: 0,
            admitted_slot_retry: 0,
            quiet_unclaimed: 0,
            display_link_skips_stale: 0,
            display_link_skips_submit_gap: 0,
            display_link_skips_target_gap: 0,
            display_link_skips_drain: 0,
            acquire_misses_timeout: 0,
            acquire_misses_slot_busy: 0,
            acquire_misses_drawable_nil: 0,
            acquire_misses_surface: 0,
            scanout_on_time: 0,
            scanout_late: 0,
            scanout_dropped: 0,
            timer_oversleeps_minor: 0,
            timer_oversleeps_major: 0,
            transactional_presents: 0,
            watchdog_rebuilds: 0,
            ca_target_phase_shifts: 0,
            last_tick_age_us: 0,
            last_raw_lead_us: 0,
            last_tick_interval_us: 0,
            drain_floor_us: 0,
            drain_plateau_us: 0,
            drain_last_pre_skip_lag_us: 0,
            drain_last_post_skip_lag_us: 0,
            drain_probes_improved: 0,
            drain_probes_unchanged: 0,
            drain_probes_inconclusive: 0,
            drain_floor_latches: 0,
        }
    }

    #[inline]
    pub const fn with_producer(mut self, producer_id: u64) -> Self {
        self.producer_id = producer_id;
        self
    }

    #[inline]
    pub const fn producer_id(&self) -> u64 {
        self.producer_id
    }

    #[inline]
    pub const fn is_monotonic_from(&self, prev: &Self) -> bool {
        self.producer_id == prev.producer_id
            && self.admitted_tick >= prev.admitted_tick
            && self.admitted_rested >= prev.admitted_rested
            && self.admitted_urgent >= prev.admitted_urgent
            && self.admitted_slot_retry >= prev.admitted_slot_retry
            && self.quiet_unclaimed >= prev.quiet_unclaimed
            && self.display_link_skips_stale >= prev.display_link_skips_stale
            && self.display_link_skips_submit_gap >= prev.display_link_skips_submit_gap
            && self.display_link_skips_target_gap >= prev.display_link_skips_target_gap
            && self.display_link_skips_drain >= prev.display_link_skips_drain
            && self.acquire_misses_timeout >= prev.acquire_misses_timeout
            && self.acquire_misses_slot_busy >= prev.acquire_misses_slot_busy
            && self.acquire_misses_drawable_nil >= prev.acquire_misses_drawable_nil
            && self.acquire_misses_surface >= prev.acquire_misses_surface
            && self.scanout_on_time >= prev.scanout_on_time
            && self.scanout_late >= prev.scanout_late
            && self.scanout_dropped >= prev.scanout_dropped
            && self.timer_oversleeps_minor >= prev.timer_oversleeps_minor
            && self.timer_oversleeps_major >= prev.timer_oversleeps_major
            && self.transactional_presents >= prev.transactional_presents
            && self.watchdog_rebuilds >= prev.watchdog_rebuilds
            && self.ca_target_phase_shifts >= prev.ca_target_phase_shifts
            && self.drain_probes_improved >= prev.drain_probes_improved
            && self.drain_probes_unchanged >= prev.drain_probes_unchanged
            && self.drain_probes_inconclusive >= prev.drain_probes_inconclusive
            && self.drain_floor_latches >= prev.drain_floor_latches
    }

    #[inline]
    pub const fn checked_delta_since(&self, baseline: &Self) -> Option<Self> {
        if !self.is_monotonic_from(baseline) {
            return None;
        }
        Some(Self {
            producer_id: 0,
            hw_period_us: self.hw_period_us,
            effective_period_us: self.effective_period_us,
            admitted_tick: self.admitted_tick - baseline.admitted_tick,
            admitted_rested: self.admitted_rested - baseline.admitted_rested,
            admitted_urgent: self.admitted_urgent - baseline.admitted_urgent,
            admitted_slot_retry: self.admitted_slot_retry - baseline.admitted_slot_retry,
            quiet_unclaimed: self.quiet_unclaimed - baseline.quiet_unclaimed,
            display_link_skips_stale: self.display_link_skips_stale
                - baseline.display_link_skips_stale,
            display_link_skips_submit_gap: self.display_link_skips_submit_gap
                - baseline.display_link_skips_submit_gap,
            display_link_skips_target_gap: self.display_link_skips_target_gap
                - baseline.display_link_skips_target_gap,
            display_link_skips_drain: self.display_link_skips_drain
                - baseline.display_link_skips_drain,
            acquire_misses_timeout: self.acquire_misses_timeout - baseline.acquire_misses_timeout,
            acquire_misses_slot_busy: self.acquire_misses_slot_busy
                - baseline.acquire_misses_slot_busy,
            acquire_misses_drawable_nil: self.acquire_misses_drawable_nil
                - baseline.acquire_misses_drawable_nil,
            acquire_misses_surface: self.acquire_misses_surface - baseline.acquire_misses_surface,
            scanout_on_time: self.scanout_on_time - baseline.scanout_on_time,
            scanout_late: self.scanout_late - baseline.scanout_late,
            scanout_dropped: self.scanout_dropped - baseline.scanout_dropped,
            timer_oversleeps_minor: self.timer_oversleeps_minor - baseline.timer_oversleeps_minor,
            timer_oversleeps_major: self.timer_oversleeps_major - baseline.timer_oversleeps_major,
            transactional_presents: self.transactional_presents - baseline.transactional_presents,
            watchdog_rebuilds: self.watchdog_rebuilds - baseline.watchdog_rebuilds,
            ca_target_phase_shifts: self.ca_target_phase_shifts - baseline.ca_target_phase_shifts,
            last_tick_age_us: self.last_tick_age_us,
            last_raw_lead_us: self.last_raw_lead_us,
            last_tick_interval_us: self.last_tick_interval_us,
            drain_floor_us: self.drain_floor_us,
            drain_plateau_us: self.drain_plateau_us,
            drain_last_pre_skip_lag_us: self.drain_last_pre_skip_lag_us,
            drain_last_post_skip_lag_us: self.drain_last_post_skip_lag_us,
            drain_probes_improved: self.drain_probes_improved - baseline.drain_probes_improved,
            drain_probes_unchanged: self.drain_probes_unchanged - baseline.drain_probes_unchanged,
            drain_probes_inconclusive: self.drain_probes_inconclusive
                - baseline.drain_probes_inconclusive,
            drain_floor_latches: self.drain_floor_latches - baseline.drain_floor_latches,
        })
    }
}

/// Cumulative spatial-node upload and chunk-arena cache counters for one renderer producer
/// (`spatial_nodes_active` is the latest observed instantaneous non-identity slot count).
///
/// Follows the same delta-on-reset contract as [`PaintKeepFastPathSnapshot`] and
/// [`PacingFastPathSnapshot`]: drops in the `spatial_nodes_active` gauge keep the active interval,
/// while a producer change or decrease in `spatial_upload_bytes`, `chunk_hits`, or `chunk_misses`
/// (e.g. renderer recreation, chunk-arena eviction on `give_back`, or counter reset) returns `None`
/// from [`Self::checked_delta_since`] so observers increment `interval_resets` and re-baseline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SpatialFastPathSnapshot {
    producer_id: u64,
    pub spatial_nodes_active: u32,
    pub spatial_upload_bytes: u64,
    pub chunk_hits: u64,
    pub chunk_misses: u64,
}

impl SpatialFastPathSnapshot {
    #[inline]
    pub const fn new() -> Self {
        Self {
            producer_id: 0,
            spatial_nodes_active: 0,
            spatial_upload_bytes: 0,
            chunk_hits: 0,
            chunk_misses: 0,
        }
    }

    #[inline]
    pub const fn with_producer(mut self, producer_id: u64) -> Self {
        self.producer_id = producer_id;
        self
    }

    #[inline]
    pub const fn producer_id(&self) -> u64 {
        self.producer_id
    }

    #[inline]
    pub const fn is_monotonic_from(&self, prev: &Self) -> bool {
        self.producer_id == prev.producer_id
            && self.spatial_upload_bytes >= prev.spatial_upload_bytes
            && self.chunk_hits >= prev.chunk_hits
            && self.chunk_misses >= prev.chunk_misses
    }

    #[inline]
    pub const fn checked_delta_since(&self, baseline: &Self) -> Option<Self> {
        if !self.is_monotonic_from(baseline) {
            return None;
        }
        Some(Self {
            producer_id: 0,
            spatial_nodes_active: self.spatial_nodes_active,
            spatial_upload_bytes: self.spatial_upload_bytes - baseline.spatial_upload_bytes,
            chunk_hits: self.chunk_hits - baseline.chunk_hits,
            chunk_misses: self.chunk_misses - baseline.chunk_misses,
        })
    }
}
