//! Adapter-aware partial-damage cap cache and sustained high-area hysteresis for modern
//! integrated GPUs.
//!
//! On bandwidth-limited integrated GPUs under `RetainedDamagePolicy::Standard` (such as Intel
//! Gen12+ UHD/Xe and AMD APUs), sustained non-scroll partial damage above ~28% of a large viewport
//! pays a full retained-texture `LoadOp::Load`/`StoreOp::Store` plus sub-rect swapchain copy that
//! costs more memory bandwidth than a single direct `LoadOp::Clear` whole-frame pass. After
//! [`IGPU_SUSTAINED_ENTER_FRAMES`] consecutive frames above [`IGPU_SUSTAINED_HIGH_PCT`], the cap
//! drops to [`IGPU_SUSTAINED_LOW_PCT`] (and loop-only patching falls through to the planner) until
//! [`IGPU_SUSTAINED_EXIT_FRAMES`] consecutive frames stay at or below [`IGPU_SUSTAINED_LOW_PCT`].
//! Transient bursts, small windows, scroll blits, `LowFillRateUma`, TBDR, and discrete GPUs are
//! unaffected.

use super::super::{Damage, exceeds_most_pct, most_pct_for_policy};
use rune_render_core::damaged::RetainedDamagePolicy;

/// Dirty-area percentage above which a frame counts as heavy on a `Standard` integrated GPU.
#[doc(hidden)] pub const IGPU_SUSTAINED_HIGH_PCT: u32 = 28;
/// Lowered partial-damage cap (and exit threshold) while sustained-area mode is active.
#[doc(hidden)] pub const IGPU_SUSTAINED_LOW_PCT: u32 = 22;
/// Consecutive heavy (`> IGPU_SUSTAINED_HIGH_PCT`) non-scroll frames required to lower the cap.
#[doc(hidden)] pub const IGPU_SUSTAINED_ENTER_FRAMES: u8 = 8;
/// Consecutive quiet (`<= IGPU_SUSTAINED_LOW_PCT`) non-scroll frames required to restore the cap.
#[doc(hidden)] pub const IGPU_SUSTAINED_EXIT_FRAMES: u8 = 4;
/// Minimum logical surface size (4 MiB) before sustained-area throttling engages, keeping small
/// popups and auxiliary windows on the standard partial-damage cap.
#[doc(hidden)] pub const IGPU_SUSTAINED_MIN_BYTES: u64 = 4 << 20;

const _: () = assert!(IGPU_SUSTAINED_LOW_PCT < IGPU_SUSTAINED_HIGH_PCT);

/// Two-state hysteresis gate switching sustained large-area iGPU animations to direct whole frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SustainedAreaGate {
    /// Standard partial-damage cap; counts consecutive frames above [`IGPU_SUSTAINED_HIGH_PCT`].
    Partial { heavy_streak: u8 },
    /// Lowered cap ([`IGPU_SUSTAINED_LOW_PCT`]); counts consecutive frames at or below it.
    WholePreferred { quiet_streak: u8 },
}

impl Default for SustainedAreaGate {
    #[inline]
    fn default() -> Self {
        Self::Partial { heavy_streak: 0 }
    }
}

impl SustainedAreaGate {
    /// Whether sustained heavy partial damage currently prefers direct whole-frame redraws.
    #[inline]
    #[doc(hidden)] pub const fn prefers_whole(self) -> bool {
        matches!(self, Self::WholePreferred { .. })
    }

    /// Returns the active integer percentage cap given the adapter's `base_pct`.
    #[inline]
    #[doc(hidden)] pub const fn effective_pct(self, base_pct: u32, eligible: bool) -> u32 {
        if eligible && self.prefers_whole() && IGPU_SUSTAINED_LOW_PCT < base_pct {
            IGPU_SUSTAINED_LOW_PCT
        } else {
            base_pct
        }
    }

    /// Advances the gate with one non-scroll partial frame covering `area_px` of `size`.
    #[inline]
    #[doc(hidden)] pub fn note_partial(&mut self, area_px: u64, size: (u32, u32)) {
        *self = match *self {
            Self::Partial { heavy_streak } => {
                if exceeds_most_pct(area_px, size, IGPU_SUSTAINED_HIGH_PCT) {
                    let next = heavy_streak.saturating_add(1);
                    if next >= IGPU_SUSTAINED_ENTER_FRAMES {
                        Self::WholePreferred { quiet_streak: 0 }
                    } else {
                        Self::Partial { heavy_streak: next }
                    }
                } else {
                    Self::Partial { heavy_streak: 0 }
                }
            }
            Self::WholePreferred { quiet_streak } => {
                if !exceeds_most_pct(area_px, size, IGPU_SUSTAINED_LOW_PCT) {
                    let next = quiet_streak.saturating_add(1);
                    if next >= IGPU_SUSTAINED_EXIT_FRAMES {
                        Self::Partial { heavy_streak: 0 }
                    } else {
                        Self::WholePreferred { quiet_streak: next }
                    }
                } else {
                    Self::WholePreferred { quiet_streak: 0 }
                }
            }
        };
    }

    /// Advances the gate after a whole-frame redraw: stays in `WholePreferred` (clearing any
    /// quiet streak) and clears an uncommitted heavy streak while in `Partial`.
    #[inline]
    #[doc(hidden)] pub fn note_whole(&mut self) {
        *self = match *self {
            Self::Partial { .. } => Self::Partial { heavy_streak: 0 },
            Self::WholePreferred { .. } => Self::WholePreferred { quiet_streak: 0 },
        };
    }

    /// Resets the gate back to `Partial` with zero streak.
    #[inline]
    #[doc(hidden)] pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Cached per-device partial-damage cap paired with its [`SustainedAreaGate`].
#[derive(Default)]
#[doc(hidden)] pub struct AdapterDamageCap {
    /// `(device_key, base_most_pct, is_standard_igpu)`.
    cached: Option<(crate::compose::DeviceKey, u32, bool)>,
    gate: SustainedAreaGate,
}

impl AdapterDamageCap {
    #[inline]
    pub(super) fn prefers_whole(&self) -> bool {
        self.cached.is_some_and(|(_, _, igpu)| igpu) && self.gate.prefers_whole()
    }

    #[inline]
    pub(super) fn reset_gate(&mut self) {
        self.gate.reset();
    }

    #[inline]
    fn is_standard_igpu(&self) -> bool {
        self.cached.is_some_and(|(_, _, igpu)| igpu)
    }

    #[inline]
    fn resolve(&mut self, gpu: &crate::render::Gpu) -> (u32, bool) {
        let key = gpu.device_key();
        if let Some((cached_key, base, igpu)) = self.cached
            && cached_key == key
        {
            return (base, igpu);
        }
        let (base, igpu) = classify_adapter(&gpu.adapter);
        self.cached = Some((key, base, igpu));
        self.gate.reset();
        (base, igpu)
    }
}

#[cold]
#[inline(never)]
fn classify_adapter(adapter: &rune_gpu::Adapter) -> (u32, bool) {
    let info = adapter.get_info();
    let policy = RetainedDamagePolicy::for_adapter_info(&info);
    let igpu = policy == RetainedDamagePolicy::Standard
        && info.device_type == rune_gpu::DeviceType::IntegratedGpu;
    (most_pct_for_policy(policy), igpu)
}

#[inline]
fn surface_meets_floor(size: (u32, u32), format: rune_gpu::TextureFormat) -> bool {
    let bpp = u64::from(format.block_copy_size(None).unwrap_or(4));
    u64::from(size.0)
        .saturating_mul(u64::from(size.1))
        .saturating_mul(bpp)
        >= IGPU_SUSTAINED_MIN_BYTES
}

/// Total clamped pixel area of `[x, y, width, height]` draw rectangles within `size`.
#[inline]
fn draw_rect_pixels(rects: &[[u32; 4]], size: (u32, u32)) -> u64 {
    let mut total = 0u64;
    for &[x, y, w, h] in rects {
        let cw = u64::from(w.min(size.0.saturating_sub(x)));
        let ch = u64::from(h.min(size.1.saturating_sub(y)));
        total = total.saturating_add(cw.saturating_mul(ch));
    }
    total
}

/// Total clamped pixel area of `[x0, y0, x1, y1]` present rectangles within `size`.
#[inline]
fn present_rect_pixels(rects: &[[i32; 4]], size: (u32, u32)) -> u64 {
    let mut total = 0u64;
    for &[x0, y0, x1, y1] in rects {
        let lx = (x0.max(0) as u32).min(size.0);
        let rx = (x1.max(0) as u32).min(size.0);
        let ty = (y0.max(0) as u32).min(size.1);
        let by = (y1.max(0) as u32).min(size.1);
        total = total.saturating_add(
            u64::from(rx.saturating_sub(lx)).saturating_mul(u64::from(by.saturating_sub(ty))),
        );
    }
    total
}

#[cfg_attr(any(target_os = "ios", target_os = "android"), allow(dead_code))]
impl Damage {
    /// Resolves and caches the adapter-aware partial-damage integer percentage cap, keyed by
    /// `gpu.device_key()` so per-frame checks avoid `Adapter::get_info()` allocations, and
    /// applies the sustained-area hysteresis cap on `Standard` integrated GPUs.
    #[inline]
    #[doc(hidden)] pub fn most_pct_for_gpu(&mut self, gpu: &crate::render::Gpu) -> u32 {
        let (base, igpu) = self.most_pct_cache.resolve(gpu);
        self.most_pct_cache.gate.effective_pct(base, igpu)
    }

    /// Records a loop-patched partial frame's `[x0, y0, x1, y1]` present rects for sustained
    /// integrated-GPU area tracking.
    #[inline]
    #[doc(hidden)] pub fn note_partial_present(
        &mut self,
        gpu: &crate::render::Gpu,
        rects: &[[i32; 4]],
        size: (u32, u32),
        format: rune_gpu::TextureFormat,
    ) {
        let (_, igpu) = self.most_pct_cache.resolve(gpu);
        if !igpu {
            return;
        }
        if !surface_meets_floor(size, format) {
            self.most_pct_cache.gate.reset();
            return;
        }
        self.most_pct_cache
            .gate
            .note_partial(present_rect_pixels(rects, size), size);
    }

    /// Records a planned partial frame's `[x, y, width, height]` draw rects for sustained
    /// integrated-GPU area tracking.
    #[inline]
    #[doc(hidden)] pub fn note_partial_draw(
        &mut self,
        rects: &[[u32; 4]],
        size: (u32, u32),
        format: rune_gpu::TextureFormat,
    ) {
        if !self.most_pct_cache.is_standard_igpu() {
            return;
        }
        if !surface_meets_floor(size, format) {
            self.most_pct_cache.gate.reset();
            return;
        }
        self.most_pct_cache
            .gate
            .note_partial(draw_rect_pixels(rects, size), size);
    }

    /// Records a whole-frame redraw for sustained integrated-GPU area tracking.
    #[inline]
    #[doc(hidden)] pub fn note_whole_damage(&mut self) {
        if self.most_pct_cache.is_standard_igpu() {
            self.most_pct_cache.gate.note_whole();
        }
    }

    /// Resets sustained integrated-GPU area tracking when a frame uses `ScrollBlit`.
    #[inline]
    #[doc(hidden)] pub fn note_scroll_damage(&mut self) {
        self.most_pct_cache.gate.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::super::MOST_PCT;

    #[test]
    fn hysteresis_enters_on_sustained_34_pct_and_exits_on_quiet_frames() {
        let size = (3840, 2096);
        let total = u64::from(size.0) * u64::from(size.1);
        let pct = |p: u64| total * p / 100;
        let mut gate = SustainedAreaGate::default();

        // Short burst below IGPU_SUSTAINED_ENTER_FRAMES stays at MOST_PCT.
        for _ in 0..(IGPU_SUSTAINED_ENTER_FRAMES - 1) {
            gate.note_partial(pct(34), size);
            assert!(!gate.prefers_whole());
            assert_eq!(gate.effective_pct(MOST_PCT, true), MOST_PCT);
        }
        // A quiet frame resets the ramp.
        gate.note_partial(pct(10), size);
        assert_eq!(gate, SustainedAreaGate::Partial { heavy_streak: 0 });

        // Sustained 34% enters WholePreferred on the 8th consecutive frame.
        for _ in 0..IGPU_SUSTAINED_ENTER_FRAMES {
            gate.note_partial(pct(34), size);
        }
        assert!(gate.prefers_whole());
        assert_eq!(gate.effective_pct(MOST_PCT, true), IGPU_SUSTAINED_LOW_PCT);
        // Non-eligible adapters keep their base cap.
        assert_eq!(gate.effective_pct(MOST_PCT, false), MOST_PCT);

        // Whole frames and frames inside the 22%..=28% hysteresis band hold WholePreferred.
        gate.note_whole();
        assert!(gate.prefers_whole());
        gate.note_partial(pct(25), size);
        assert_eq!(gate, SustainedAreaGate::WholePreferred { quiet_streak: 0 });

        // Quiet frames (<= 22%) must be consecutive to exit.
        for _ in 0..(IGPU_SUSTAINED_EXIT_FRAMES - 1) {
            gate.note_partial(pct(5), size);
            assert!(gate.prefers_whole());
        }
        gate.note_whole();
        assert_eq!(gate, SustainedAreaGate::WholePreferred { quiet_streak: 0 });
        for _ in 0..IGPU_SUSTAINED_EXIT_FRAMES {
            gate.note_partial(pct(22), size);
        }
        assert!(!gate.prefers_whole());
        assert_eq!(gate.effective_pct(MOST_PCT, true), MOST_PCT);
    }

    #[test]
    fn rect_pixel_helpers_clamp_and_surface_floor_filters_small_windows() {
        let size = (100, 100);
        assert_eq!(draw_rect_pixels(&[[80, 90, 50, 50]], size), 200);
        assert_eq!(present_rect_pixels(&[[-10, 10, 20, 120], [50, 50, 40, 60]], size), 1800);
        let fmt = rune_gpu::TextureFormat::Bgra8Unorm;
        assert!(!surface_meets_floor((400, 300), fmt));
        assert!(surface_meets_floor((1920, 1080), fmt));
        assert!(surface_meets_floor((3840, 2096), fmt));
    }
}
