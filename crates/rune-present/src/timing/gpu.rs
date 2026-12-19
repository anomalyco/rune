//! GPU workload, damage-ratio, async GPU timestamp, and adapter/swapchain metadata records
//! carried through [`super::stage::FrameObservation`] and [`super::encoded::FrameEncoded`].
//!
//! Zero GPU or windowing dependencies: pure data structures and arithmetic shared between `rune`,
//! `rune-render`, and `rune-perf-monitor` across native and `wasm32` targets.

use std::sync::Arc;

/// Cumulative per-reason counts for GPU frames that drew whole instead of partial damage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct DamageWholeReasons {
    /// Changed area exceeded the partial-damage threshold (`"most of it changed"`,
    /// `"low fill rate uma area"`).
    pub most_changed: u64,
    /// Too many disjoint dirty rectangles changed (`"many changed"`).
    pub many_changed: u64,
    /// Instance ordering prevented partial diffing (`"reordered"`).
    pub reordered: u64,
    /// Non-in-place layer, backdrop blur, effect, or native surface hazard prevented partial
    /// redraw (`"layer"`, `"backdrop blur"`, `"effect"`, `"surface"`).
    pub layer_or_effect: u64,
    /// Surface, adapter, environment, or composition policy forced whole frames
    /// (`"surface forces whole"`, `"legacy intel dx12"`, `"dx12 warp"`, `"discrete gpu"`, `"whole frames"`,
    /// `"not in place"`, `"alpha"`, `"compositor"`, `"translucent clear"`).
    pub surface_forces_whole: u64,
    /// Retained kept frame was behind, priming, resized, cleared, or missing
    /// (`"kept behind"`, `"new size, colour or swap chain"`, `"no previous frame"`,
    /// `"a new swap chain"`, `"first"`, `"size"`, `"clear"`, `"no copy or blit"`, `"empty"`).
    pub kept_behind_or_init: u64,
    /// Glyph atlas reset/eviction/fill or fade-stop change forced a whole redraw (`"glyph atlas"`,
    /// `"glyph atlas reset"`, `"glyph atlas fill"`, `"fade stops"`).
    pub glyph_atlas: u64,
    /// Full-page image atlas upload forced a whole redraw (`"image"`).
    pub image: u64,
    /// Retained scroll-pose fast path or arming frame (`"retained pose"`, `"retained pose arm"`).
    pub retained_pose: u64,
    /// Unfocused window suppressed retained partial damage (`"unfocused"`).
    pub unfocused_gate: u64,
    /// Adaptive partial-damage gate suppressed partial damage (`"damage gate"`).
    pub damage_gate: u64,
    /// Apple TBDR area threshold forced a whole redraw (`"apple tbdr area"`).
    pub tbdr_area: u64,
    /// Apple TBDR surface-size cap forced a whole redraw (`"apple tbdr size"`).
    pub tbdr_size: u64,
    /// Scroll-blit partial damage fell back to whole (`"scroll"`, `"scroll blit"`).
    pub scroll_fallback: u64,
    /// Win32 synchronized drag-resize path always redraws whole (`"drag resize sync"`).
    pub drag_resize: u64,
    /// Any other whole-frame fallback reason.
    pub other: u64,
}

impl DamageWholeReasons {
    /// Classifies a static whole-frame reason string and increments the matching bucket.
    #[inline]
    pub fn record_reason(&mut self, reason: &str) {
        match reason {
            "most of it changed" | "low fill rate uma area" => {
                self.most_changed = self.most_changed.saturating_add(1);
            }
            "many changed" => self.many_changed = self.many_changed.saturating_add(1),
            "reordered" => self.reordered = self.reordered.saturating_add(1),
            "layer" | "backdrop blur" | "effect" | "surface" => {
                self.layer_or_effect = self.layer_or_effect.saturating_add(1);
            }
            "surface forces whole"
            | "legacy intel dx12"
            | "dx12 warp"
            | "discrete gpu"
            | "whole frames"
            | "not in place"
            | "alpha"
            | "compositor"
            | "translucent clear" => {
                self.surface_forces_whole = self.surface_forces_whole.saturating_add(1);
            }
            "new size, colour or swap chain"
            | "kept behind"
            | "no previous frame"
            | "a new swap chain"
            | "first"
            | "size"
            | "clear"
            | "no copy or blit"
            | "empty" => {
                self.kept_behind_or_init = self.kept_behind_or_init.saturating_add(1);
            }
            "glyph atlas" | "glyph atlas reset" | "glyph atlas fill" | "fade stops" => {
                self.glyph_atlas = self.glyph_atlas.saturating_add(1);
            }
            "image" => self.image = self.image.saturating_add(1),
            "retained pose" | "retained pose arm" => {
                self.retained_pose = self.retained_pose.saturating_add(1);
            }
            "unfocused" => self.unfocused_gate = self.unfocused_gate.saturating_add(1),
            "damage gate" => self.damage_gate = self.damage_gate.saturating_add(1),
            "apple tbdr area" => self.tbdr_area = self.tbdr_area.saturating_add(1),
            "apple tbdr size" => self.tbdr_size = self.tbdr_size.saturating_add(1),
            "scroll" | "scroll blit" => {
                self.scroll_fallback = self.scroll_fallback.saturating_add(1);
            }
            "drag resize sync" => self.drag_resize = self.drag_resize.saturating_add(1),
            _ => self.other = self.other.saturating_add(1),
        }
    }

    /// Sum across all whole-frame fallback buckets.
    #[inline]
    pub const fn total(&self) -> u64 {
        self.most_changed
            .saturating_add(self.many_changed)
            .saturating_add(self.reordered)
            .saturating_add(self.layer_or_effect)
            .saturating_add(self.surface_forces_whole)
            .saturating_add(self.kept_behind_or_init)
            .saturating_add(self.glyph_atlas)
            .saturating_add(self.image)
            .saturating_add(self.retained_pose)
            .saturating_add(self.unfocused_gate)
            .saturating_add(self.damage_gate)
            .saturating_add(self.tbdr_area)
            .saturating_add(self.tbdr_size)
            .saturating_add(self.scroll_fallback)
            .saturating_add(self.drag_resize)
            .saturating_add(self.other)
    }

    /// Returns `true` when every bucket is greater than or equal to `prev`.
    #[inline]
    pub const fn is_monotonic_from(&self, prev: &Self) -> bool {
        self.most_changed >= prev.most_changed
            && self.many_changed >= prev.many_changed
            && self.reordered >= prev.reordered
            && self.layer_or_effect >= prev.layer_or_effect
            && self.surface_forces_whole >= prev.surface_forces_whole
            && self.kept_behind_or_init >= prev.kept_behind_or_init
            && self.glyph_atlas >= prev.glyph_atlas
            && self.image >= prev.image
            && self.retained_pose >= prev.retained_pose
            && self.unfocused_gate >= prev.unfocused_gate
            && self.damage_gate >= prev.damage_gate
            && self.tbdr_area >= prev.tbdr_area
            && self.tbdr_size >= prev.tbdr_size
            && self.scroll_fallback >= prev.scroll_fallback
            && self.drag_resize >= prev.drag_resize
            && self.other >= prev.other
    }

    /// Computes `self - baseline` per bucket when monotonic; returns `None` if any counter
    /// decreased.
    #[inline]
    pub const fn checked_delta_since(&self, baseline: &Self) -> Option<Self> {
        if !self.is_monotonic_from(baseline) {
            return None;
        }
        Some(Self {
            most_changed: self.most_changed - baseline.most_changed,
            many_changed: self.many_changed - baseline.many_changed,
            reordered: self.reordered - baseline.reordered,
            layer_or_effect: self.layer_or_effect - baseline.layer_or_effect,
            surface_forces_whole: self.surface_forces_whole - baseline.surface_forces_whole,
            kept_behind_or_init: self.kept_behind_or_init - baseline.kept_behind_or_init,
            glyph_atlas: self.glyph_atlas - baseline.glyph_atlas,
            image: self.image - baseline.image,
            retained_pose: self.retained_pose - baseline.retained_pose,
            unfocused_gate: self.unfocused_gate - baseline.unfocused_gate,
            damage_gate: self.damage_gate - baseline.damage_gate,
            tbdr_area: self.tbdr_area - baseline.tbdr_area,
            tbdr_size: self.tbdr_size - baseline.tbdr_size,
            scroll_fallback: self.scroll_fallback - baseline.scroll_fallback,
            drag_resize: self.drag_resize - baseline.drag_resize,
            other: self.other - baseline.other,
        })
    }
}

/// Cumulative per-window GPU partial-damage vs whole-frame fallback snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct DamageFastPathSnapshot {
    producer_id: u64,
    /// Cumulative GPU frames drawn and presented with partial damage.
    pub partial_frames: u64,
    /// Cumulative GPU frames drawn whole.
    pub whole_frames: u64,
    /// Cumulative sum of per-frame `damage_pct` (`0..=100`) across all observed GPU frames.
    pub damage_pct_sum: u64,
    /// Cumulative whole-frame fallback counts by reason.
    pub whole_reasons: DamageWholeReasons,
}

impl DamageFastPathSnapshot {
    /// Creates a zero-initialized damage fast-path snapshot.
    #[inline]
    pub const fn new() -> Self {
        Self {
            producer_id: 0,
            partial_frames: 0,
            whole_frames: 0,
            damage_pct_sum: 0,
            whole_reasons: DamageWholeReasons {
                most_changed: 0,
                many_changed: 0,
                reordered: 0,
                layer_or_effect: 0,
                surface_forces_whole: 0,
                kept_behind_or_init: 0,
                glyph_atlas: 0,
                image: 0,
                retained_pose: 0,
                unfocused_gate: 0,
                damage_gate: 0,
                tbdr_area: 0,
                tbdr_size: 0,
                scroll_fallback: 0,
                drag_resize: 0,
                other: 0,
            },
        }
    }

    /// Tags this snapshot with the owning window producer's internal `producer_id`.
    #[inline]
    pub const fn with_producer(mut self, producer_id: u64) -> Self {
        self.producer_id = producer_id;
        self
    }

    /// Opaque monotonic producer identifier distinguishing independent window hosts.
    /// Never serialize into exported captures or UI text.
    #[inline]
    pub const fn producer_id(&self) -> u64 {
        self.producer_id
    }

    /// Total GPU frames classified (`partial_frames + whole_frames`).
    #[inline]
    pub const fn total_frames(&self) -> u64 {
        self.partial_frames.saturating_add(self.whole_frames)
    }

    /// Records one presented GPU frame's damage percentage (`0..=100`) and optional whole-frame
    /// reason (`None` for partial frames, `Some(reason)` for whole frames).
    #[inline]
    pub fn record_frame(&mut self, damage_pct: u8, whole_why: Option<&str>) {
        let clamped = damage_pct.min(100);
        self.damage_pct_sum = self.damage_pct_sum.saturating_add(u64::from(clamped));
        match whole_why {
            Some(why) => {
                self.whole_frames = self.whole_frames.saturating_add(1);
                self.whole_reasons.record_reason(why);
            }
            None => {
                self.partial_frames = self.partial_frames.saturating_add(1);
            }
        }
    }

    /// Returns `true` when `self` comes from the same producer as `prev` and no counter decreased.
    #[inline]
    pub const fn is_monotonic_from(&self, prev: &Self) -> bool {
        self.producer_id == prev.producer_id
            && self.partial_frames >= prev.partial_frames
            && self.whole_frames >= prev.whole_frames
            && self.damage_pct_sum >= prev.damage_pct_sum
            && self.whole_reasons.is_monotonic_from(&prev.whole_reasons)
    }

    /// Computes `self - baseline` across all counters when emitted by the same producer with
    /// monotonic counters.
    #[inline]
    pub const fn checked_delta_since(&self, baseline: &Self) -> Option<Self> {
        if !self.is_monotonic_from(baseline) {
            return None;
        }
        let Some(whole_reasons) = self
            .whole_reasons
            .checked_delta_since(&baseline.whole_reasons)
        else {
            return None;
        };
        Some(Self {
            producer_id: 0,
            partial_frames: self.partial_frames - baseline.partial_frames,
            whole_frames: self.whole_frames - baseline.whole_frames,
            damage_pct_sum: self.damage_pct_sum - baseline.damage_pct_sum,
            whole_reasons,
        })
    }
}

/// Per-frame GPU workload, damage ratio, and optional GPU execution duration for a `Drawn` frame.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FrameGpuStats {
    /// GPU render time in microseconds when already resolved for this frame (`None` while in
    /// flight in the async timestamp ring or when `TIMESTAMP_QUERY` is unavailable).
    pub gpu_us: Option<u32>,
    /// Total GPU draw calls (`RenderPass::draw`) encoded during this frame (saturated at `u16::MAX`).
    pub draw_calls: u16,
    /// Total GPU render passes (`CommandEncoder::begin_render_pass`) encoded during this frame
    /// (saturated at `u8::MAX`).
    pub render_passes: u8,
    /// Fraction of the surface area redrawn (`0..=100`, where `100` denotes a whole frame).
    pub damage_pct: u8,
    /// Static reason why the frame drew whole, or `None` for partial-damage frames.
    pub whole_why: Option<&'static str>,
}

impl FrameGpuStats {
    /// Constructs a [`FrameGpuStats`] record, clamping `damage_pct` to `0..=100`.
    #[inline]
    pub const fn new(
        gpu_us: Option<u32>,
        draw_calls: u16,
        render_passes: u8,
        damage_pct: u8,
        whole_why: Option<&'static str>,
    ) -> Self {
        let damage_pct = if damage_pct > 100 { 100 } else { damage_pct };
        Self {
            gpu_us,
            draw_calls,
            render_passes,
            damage_pct,
            whole_why,
        }
    }
}

/// One asynchronously completed GPU render-pass timestamp sample correlated to its `FrameEncoded::seq`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CompletedGpuTime {
    /// Per-window frame sequence number matching [`super::encoded::FrameEncoded::seq`].
    pub seq: u64,
    /// Elapsed GPU render execution time in microseconds.
    pub gpu_us: u32,
}

/// Hardware GPU adapter, driver, and swapchain metadata for a live window.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GpuMeta {
    pub adapter_name: Arc<str>,
    pub vendor_id: u32,
    pub device_id: u32,
    pub backend: &'static str,
    pub driver: Arc<str>,
    pub driver_info: Arc<str>,
    pub surface_format: Arc<str>,
    pub present_mode: &'static str,
    pub frame_latency: u32,
    pub forces_whole_frames: bool,
}

impl Default for GpuMeta {
    fn default() -> Self {
        Self {
            adapter_name: Arc::from(""),
            vendor_id: 0,
            device_id: 0,
            backend: "",
            driver: Arc::from(""),
            driver_info: Arc::from(""),
            surface_format: Arc::from(""),
            present_mode: "",
            frame_latency: 0,
            forces_whole_frames: false,
        }
    }
}

/// Computes the rounded percentage (`0..=100`) of a `size = (width, height)` surface covered by
/// `[left, top, right, bottom]` device-pixel damage rectangles.
#[inline]
pub fn damage_area_pct(rects: &[[i32; 4]], size: (u32, u32)) -> u8 {
    let total_px = u64::from(size.0).saturating_mul(u64::from(size.1));
    if total_px == 0 || rects.is_empty() {
        return 0;
    }
    let max_x = i32::try_from(size.0).unwrap_or(i32::MAX);
    let max_y = i32::try_from(size.1).unwrap_or(i32::MAX);
    let mut area = 0u64;
    for &[left, top, right, bottom] in rects {
        let x0 = left.clamp(0, max_x);
        let y0 = top.clamp(0, max_y);
        let x1 = right.clamp(x0, max_x);
        let y1 = bottom.clamp(y0, max_y);
        let w = (x1 - x0) as u64;
        let h = (y1 - y0) as u64;
        area = area.saturating_add(w.saturating_mul(h));
    }
    if area == 0 {
        return 0;
    }
    let area = u128::from(area.min(total_px));
    let total = u128::from(total_px);
    ((area * 100 + total / 2) / total).max(1) as u8
}
