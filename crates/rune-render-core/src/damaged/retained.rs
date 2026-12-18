//! Explicit retention lifecycle for the full-window `"last frame"` partial-damage texture.
//!
//! Requiring two consecutive matching eligible partial-damage frames before allocating `"last frame"`
//! (`Cold -> Priming -> Primed -> Behind -> Current`) keeps sparse boot updates, single post-rest
//! notifications, and whole-frame resize/scroll bursts from allocating or pinning a full-viewport
//! GPU texture. On Apple Silicon TBDR and `wasm32`, viewports above `8 MiB` stay `Cold` and draw
//! whole directly in TBDR tile SRAM with `0 B` retained VRAM (keeping `<= 8 MiB` popups on 2-frame
//! priming), while cold `1 px` synthetic-present empty-damage frames never allocate `"last frame"`.

use super::hazards::RetainedHazards;
use rune_core::time::Instant;
use std::time::Duration;

mod blit;
mod policy;
pub mod purge;
pub use self::blit::{Blit, Clear, OffsetBlit};
pub use self::policy::{
    LOW_FILL_RATE_UMA_GATE_MIN_BYTES, RetainedDamagePolicy, UNFOCUSED_ACTIVE_PARTIAL_MAX_INTERVAL,
    is_intel_pre_xe_integrated_device_id, is_low_fill_rate_uma,
};
pub use self::purge::{PromoteResult, classify_promotion};

/// Whether this build targets an Apple Silicon TBDR GPU (`aarch64` macOS/iOS, excluding
/// `x86_64` Intel/AMD Macs).
pub const IS_APPLE_SILICON_TBDR: bool = cfg!(all(target_vendor = "apple", target_arch = "aarch64"));

/// Whether this build enables the Apple Silicon TBDR / `wasm32` retained-damage policy
/// (`> 8 MiB` bypass and 16-frame `Behind` release).
pub const USE_TBDR_RETAINED_GATE: bool = cfg!(any(
    all(target_vendor = "apple", target_arch = "aarch64"),
    target_arch = "wasm32"
));
const _: () = assert!(!IS_APPLE_SILICON_TBDR || USE_TBDR_RETAINED_GATE);

/// Maximum logical byte size (`width * height * bpp`) of the full-window `"last frame"`
/// partial-damage texture allowed on Apple Silicon TBDR GPUs (`8 MiB`).
///
/// Keeps `<= 8 MiB` popups/panels on 2-frame priming while full Retina windows (`> 8 MiB`) draw
/// whole directly in Apple TBDR tile SRAM with `0 B` retained-damage VRAM.
pub const APPLE_TBDR_RETAINED_MAX_BYTES: u64 = 8 << 20;

/// Maximum logical byte size allowed on mobile Vulkan/GLES TBDR GPUs (`32 MiB`).
pub const MOBILE_TBDR_RETAINED_MAX_BYTES: u64 = 32 << 20;

/// Logical byte size floor (`8 MiB`) above which mobile TBDR GPUs gate `"last frame"`
/// allocation behind [`APPLE_TBDR_SMALL_AREA_FRAMES`] consecutive small-area frames.
pub const APPLE_TBDR_GATE_MIN_BYTES: u64 = 8 << 20;
const _: () = assert!(APPLE_TBDR_GATE_MIN_BYTES <= APPLE_TBDR_RETAINED_MAX_BYTES);
const _: () = assert!(APPLE_TBDR_GATE_MIN_BYTES < MOBILE_TBDR_RETAINED_MAX_BYTES);

/// Consecutive small-area (`<= 20%` viewport) armed frames required on Apple Silicon TBDR
/// viewports above [`APPLE_TBDR_GATE_MIN_BYTES`] before allocating `"last frame"`.
pub const APPLE_TBDR_SMALL_AREA_FRAMES: u32 = 8;
const _: () = assert!(APPLE_TBDR_SMALL_AREA_FRAMES >= 2);

/// Consecutive whole/unarmed/failed frames `RetainedState::Behind` keeps a gated
/// `"last frame"` texture warm on Apple Silicon TBDR / low-fill-rate UMA before releasing it.
pub const APPLE_TBDR_BEHIND_RELEASE_FRAMES: u32 = 16;
const _: () = assert!(APPLE_TBDR_BEHIND_RELEASE_FRAMES >= 2);
const _: () = assert!(APPLE_TBDR_BEHIND_RELEASE_FRAMES <= BEHIND_RELEASE_FRAMES);

/// Tracks the clear-quad `Instance` bytes confirmed resident in `Renderer::clear_quad` via
/// [`crate::layers_core::descriptor::SlotMeta`] + [`crate::layers_core::descriptor::DescriptorCommit`].
///
/// Staged writes stay pending until the flushing `CommandEncoder` finishes on the GPU
/// (`on_submitted_work_done`), so held unsubmitted encoders, dropped encoders (`Staging::lost()`),
/// GPU errors (`GpuHost::error_gen()`), device loss, and detached renderers (`host_hooks == None`)
/// always fail closed and re-upload.
pub struct ClearQuadCache {
    fills: [crate::Instance; super::MAX_RECTS],
    len: u8,
    meta: crate::layers_core::descriptor::SlotMeta,
}

impl Default for ClearQuadCache {
    #[inline]
    fn default() -> Self {
        Self {
            fills: [bytemuck::Zeroable::zeroed(); super::MAX_RECTS],
            len: 0,
            meta: crate::layers_core::descriptor::SlotMeta::new(),
        }
    }
}

impl ClearQuadCache {
    #[inline]
    pub fn invalidate(&mut self) { self.len = 0; self.meta.invalidate(); }

    #[inline]
    pub fn cached_len(&self) -> usize { usize::from(self.len) }

    /// Returns `true` when `fills` must be uploaded into `Renderer::clear_quad`.
    #[inline]
    pub fn needs_upload(&self, fills: &[crate::Instance], ctx: crate::layers_core::descriptor::DescriptorCtx) -> bool {
        if fills.is_empty() { return false; }
        if ctx.device_lost || self.len == 0 || usize::from(self.len) < fills.len() || !self.meta.is_confirmed_for(ctx) {
            return true;
        }
        bytemuck::cast_slice::<crate::Instance, u8>(&self.fills[..fills.len()])
            != bytemuck::cast_slice::<crate::Instance, u8>(fills)
    }

    /// Records `fills` as staged into `Renderer::clear_quad` for `ctx`, remaining pending until
    /// `commit` flushes into an encoder that completes on the GPU.
    #[inline]
    pub fn record_upload(
        &mut self,
        fills: &[crate::Instance],
        ctx: crate::layers_core::descriptor::DescriptorCtx,
        commit: &mut crate::layers_core::descriptor::DescriptorCommit,
    ) {
        if ctx.device_lost || fills.is_empty() || fills.len() > super::MAX_RECTS {
            self.len = 0;
            self.meta.invalidate();
            return;
        }
        self.fills[..fills.len()].copy_from_slice(fills);
        self.len = fills.len() as u8;
        self.meta.stage_new_value(ctx);
        self.meta.record_flushed_write(ctx, commit);
    }
}

/// Total clamped pixel area covered by up to [`super::MAX_RECTS`] armed `[x, y, w, h]`
/// rectangles within a `size` viewport (conservative upper bound if rectangles overlap).
#[inline]
pub fn armed_rect_pixels(rects: &[[u32; 4]], size: (u32, u32)) -> u64 {
    let mut total = 0u64;
    for &[x, y, w, h] in rects.iter().take(super::MAX_RECTS) {
        let cw = u64::from(w.min(size.0.saturating_sub(x)));
        let ch = u64::from(h.min(size.1.saturating_sub(y)));
        total = total.saturating_add(cw.saturating_mul(ch));
    }
    total
}

/// Target signature required for a retained full-window `"last frame"` damage texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetainedSpec {
    pub size: (u32, u32),
    pub format: rune_gpu::TextureFormat,
    pub view_format: rune_gpu::TextureFormat,
    pub needs_blit: bool,
}

impl RetainedSpec {
    /// Logical texel size (`width * height * bpp`) of a retained `"last frame"` texture.
    #[inline]
    pub fn logical_bytes_for(size: (u32, u32), format: rune_gpu::TextureFormat) -> u64 {
        let bpp = u64::from(format.block_copy_size(None).unwrap_or(4));
        u64::from(size.0).saturating_mul(u64::from(size.1)).saturating_mul(bpp)
    }
    #[inline]
    pub fn exceeds_apple_tbdr_cap_for(size: (u32, u32), format: rune_gpu::TextureFormat) -> bool { Self::logical_bytes_for(size, format) > APPLE_TBDR_RETAINED_MAX_BYTES }
    #[inline]
    pub fn exceeds_apple_tbdr_gate_for(size: (u32, u32), format: rune_gpu::TextureFormat) -> bool { Self::logical_bytes_for(size, format) > APPLE_TBDR_GATE_MIN_BYTES }
    #[inline]
    pub fn is_small_area_for(size: (u32, u32), armed_pixels: u64) -> bool {
        let viewport = u64::from(size.0).saturating_mul(u64::from(size.1));
        viewport > 0 && armed_pixels > 0 && armed_pixels.saturating_mul(5) <= viewport
    }
    #[inline]
    pub fn logical_bytes(self) -> u64 { Self::logical_bytes_for(self.size, self.format) }
    #[inline]
    pub fn exceeds_apple_tbdr_cap(self) -> bool { self.logical_bytes() > APPLE_TBDR_RETAINED_MAX_BYTES }
    #[inline]
    pub fn exceeds_apple_tbdr_gate(self) -> bool { self.logical_bytes() > APPLE_TBDR_GATE_MIN_BYTES }
    #[inline]
    pub fn is_small_area(self, armed_pixels: u64) -> bool { Self::is_small_area_for(self.size, armed_pixels) }
}

/// The window's allocated `"last frame"` texture and its hazard snapshot.
pub struct Retained {
    pub texture: rune_staging::OwnedTexture,
    pub view: rune_gpu::TextureView,
    pub view_format: rune_gpu::TextureFormat,
    pub blit_bind: Option<rune_gpu::BindGroup>,
    pub hazards: RetainedHazards,
    /// Lazily allocated ping-pong backing texture used during active GPU scroll-blit bursts.
    pub scroll_back: Option<super::scroll_blit::ScrollBack>,
}

impl Retained {
    fn matches_geometry_and_format(&self, spec: RetainedSpec) -> bool {
        (self.texture.width(), self.texture.height()) == spec.size
            && self.texture.format() == spec.format
            && self.view_format == spec.view_format
    }

    pub fn matches(&self, spec: RetainedSpec) -> bool {
        self.matches_geometry_and_format(spec) && (!spec.needs_blit || self.blit_bind.is_some())
    }

    /// Like [`Self::matches`], requiring `COPY_DST` when `!spec.needs_blit` so copy-path
    /// `ScrollBlit` reallocates when switching from `copy_dst = false` to `true`.
    pub fn matches_scroll(&self, spec: RetainedSpec) -> bool {
        self.matches(spec)
            && (spec.needs_blit || self.texture.usage().contains(rune_gpu::TextureUsages::COPY_DST))
    }

    #[inline]
    fn behind_release_frames(&self, policy: RetainedDamagePolicy) -> u32 {
        let size = (self.texture.width(), self.texture.height());
        let format = self.texture.format();
        if policy.shortens_behind_release_for(size, format) {
            APPLE_TBDR_BEHIND_RELEASE_FRAMES
        } else {
            BEHIND_RELEASE_FRAMES
        }
    }
}

/// Consecutive whole/unarmed/failed frames `RetainedState::Behind` keeps the full-window
/// `"last frame"` texture warm before releasing it and returning to `RetainedState::Cold`
/// across all target sizes.
pub const BEHIND_RELEASE_FRAMES: u32 = 16;
const _: () = assert!(BEHIND_RELEASE_FRAMES >= 2);

/// Drawn frames without a `KeptDraw::Partial` draw before periodic active soft trim
/// (`Renderer::trim_unused`) releases `RetainedState::Current`/`Behind`.
pub const ACTIVE_TRIM_RELEASE_FRAMES: u32 = BEHIND_RELEASE_FRAMES;
const _: () = assert!(ACTIVE_TRIM_RELEASE_FRAMES >= 2);

/// Maximum monotonic age without a `KeptDraw::Partial` draw before active soft trim releases
/// `RetainedState::Current` (shortened from `4 s` -> `2 s` to align with idle rest).
pub const ACTIVE_TRIM_CURRENT_MAX_AGE: Duration = Duration::from_secs(2);
/// Maximum monotonic age in `RetainedState::Behind` before active soft trim releases it.
pub const ACTIVE_TRIM_BEHIND_MAX_AGE: Duration = Duration::from_secs(2);
/// Sustained window unfocus duration after which `retained_damage` is released and suppressed
/// until focus returns (`2 s`).
pub const UNFOCUSED_RETAINED_RELEASE_AFTER: Duration = Duration::from_secs(2);

/// Explicit small-area streak gate for mobile TBDR viewports exceeding
/// [`APPLE_TBDR_GATE_MIN_BYTES`] (`> 8 MiB`, `<= 32 MiB`). Any whole-frame, failed, resized, or
/// `> 20%` dirty draw resets the gate to [`RetainedState::Cold`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TbdrDamageGate {
    /// Small-area frame armed with `streak` prior matching frames (`0..APPLE_TBDR_SMALL_AREA_FRAMES`).
    Armed { spec: RetainedSpec, streak: u32 },
    /// `streak` consecutive matching small-area frames completed; allocates at `APPLE_TBDR_SMALL_AREA_FRAMES`.
    Settled { spec: RetainedSpec, streak: u32 },
}

/// Explicit retention state machine for `"last frame"`.
#[derive(Default)]
pub enum RetainedState {
    /// No retained texture allocated and no preceding eligible partial-damage frame.
    #[default]
    Cold,
    /// Unallocated while unfocused since `since`: suppresses non-scroll allocations until focus.
    ColdUnfocused { since: Instant },
    /// Apple Silicon TBDR `> 8 MiB` small-area streak gate awaiting consecutive `<= 20%` frames.
    TbdrGate(TbdrDamageGate),
    /// First eligible partial-damage frame armed for `spec` (draws whole directly, no allocation).
    Priming(RetainedSpec),
    /// One consecutive eligible partial-damage frame completed for `spec`; next match allocates.
    Primed(RetainedSpec),
    /// Unfocused `ArmScroll` priming for `spec`; `since` tracks the last active scroll instant.
    PrimingUnfocused { spec: RetainedSpec, since: Instant },
    /// Unfocused `ArmScroll` primed for `spec`; next matching `ArmScroll` allocates with `since`.
    PrimedUnfocused { spec: RetainedSpec, since: Instant },
    /// `"last frame"` is allocated, but its pixels lag the last presented frame; the next armed
    /// draw catches it up whole and promotes to [`Self::Current`]. `frames` counts consecutive
    /// whole/unarmed/failed draws and retires after [`BEHIND_RELEASE_FRAMES`] (`16`) across all
    /// target sizes. Preserves the partial baseline across whole catch-up draws.
    Behind {
        behind_since: Instant,
        last_partial_at: Instant,
        unfocused_since: Option<Instant>,
        retained: Retained,
        frames: u32,
        frames_since_partial: u32,
    },
    /// `"last frame"` is allocated and matches the last presented frame, so the next armed draw
    /// redraws only the dirty rectangles (`KeptDraw::Partial`). `frames_since_partial` counts
    /// drawn frames elapsed since allocation or the last `KeptDraw::Partial` draw; periodic
    /// active trim releases it after [`ACTIVE_TRIM_CURRENT_MAX_AGE`] (`4 s`),
    /// [`ACTIVE_TRIM_RELEASE_FRAMES`] (`16`), or sustained unfocus (`>= 2 s`).
    Current {
        last_partial_at: Instant,
        unfocused_since: Option<Instant>,
        retained: Retained,
        frames_since_partial: u32,
    },
}

/// Events driving [`RetainedState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetainedEvent {
    /// A partial-damage frame is being armed for `spec` covering `armed_pixels` target pixels.
    /// `synthetic_present` is `true` only for empty-damage `[[0, 0, 1, 1]]` synthetic presents.
    Arm {
        spec: RetainedSpec,
        armed_pixels: u64,
        synthetic_present: bool,
    },
    /// A validated GPU scroll-blit frame is being armed for `spec`, preserving 2-frame priming
    /// on TBDR policies instead of waiting on `TbdrDamageGate`.
    ArmScroll { spec: RetainedSpec },
    /// An armed draw is beginning GPU encoding (demotes `Current` to `Behind` until completion so
    /// a mid-draw panic leaves the next frame to catch up whole).
    BeginDraw,
    /// An armed draw finished encoding cleanly (`partial`: `true` for `KeptDraw::Partial`,
    /// `false` for whole catch-up or priming draws).
    FinishDraw { partial: bool },
    /// The frame drew whole (unarmed), aborted on a hazard/clear/size mismatch, or recovered from
    /// a poisoned damage lock.
    DrawFailedOrUnarmed,
    /// Native window focus changed (`false` starts the `2 s` unfocus release clock; `true`
    /// clears it and resumes normal priming).
    WindowFocus { focused: bool },
    /// Visible idle rest (`Renderer::give_back(false)`): releases `Current`/`Behind` and resets
    /// priming across all platforms without blocking on GPU work.
    IdleTrim,
    /// Periodic active soft trim: expire by frame count, monotonic age, or sustained unfocus.
    ActiveTrim,
    /// Explicit release of retained damage (`give_back(true)`, `release_damage_retained`, `invalidate_damage`).
    Release,
}

/// Effect returned by [`RetainedState::step`] for the caller to execute outside the transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetainedEffect {
    None,
    /// Draw this first eligible frame whole directly to the presentation drawable (no allocation).
    PrimeDirect,
    /// Allocate `"last frame"` for the armed `RetainedSpec` and install via [`RetainedState::install`].
    Allocate,
    /// Existing `"last frame"` texture matches the armed `RetainedSpec`; reuse it.
    Reuse,
}

impl RetainedState {
    /// Transitions `self` on `event` using the compile-time target default policy, returning the
    /// next caller effect together with any retired `Retained` GPU handle so the caller can drop
    /// GPU resources outside the damage mutex.
    pub fn step(&mut self, event: RetainedEvent) -> (RetainedEffect, Option<Retained>) {
        self.step_with_policy(event, RetainedDamagePolicy::platform_default())
    }

    /// Like [`Self::step`], with an explicit `apple_tbdr` switch for cross-platform unit tests.
    pub fn step_with_apple_tbdr(&mut self, event: RetainedEvent, apple_tbdr: bool) -> (RetainedEffect, Option<Retained>) {
        let policy = if apple_tbdr { RetainedDamagePolicy::AppleTbdr } else { RetainedDamagePolicy::Standard };
        self.step_with_policy(event, policy)
    }

    /// Transitions `self` on `event` under an explicit [`RetainedDamagePolicy`].
    pub fn step_with_policy(&mut self, event: RetainedEvent, policy: RetainedDamagePolicy) -> (RetainedEffect, Option<Retained>) {
        self.step_with_clock(event, policy, rune_core::time::now)
    }

    /// Arm a matching allocation in place: reuse never renews either expiry clock.
    fn arm(
        &mut self,
        spec: RetainedSpec,
        armed_pixels: u64,
        scroll_blit: bool,
        synthetic_present: bool,
        policy: RetainedDamagePolicy,
    ) -> (RetainedEffect, Option<Retained>) {
        let gated = !scroll_blit && policy.gates_small_area_for(spec.size, spec.format);
        let eligible = !gated || synthetic_present || spec.is_small_area(armed_pixels);
        if policy.exceeds_cap_for(spec.size, spec.format) {
            return (RetainedEffect::None, self.release());
        }
        if self.as_allocated().is_some_and(|r| if scroll_blit { r.matches_scroll(spec) } else { r.matches(spec) }) {
            if !eligible { return (RetainedEffect::None, None); }
            if let Some((r, _)) = self.as_allocated_mut()
                && purge::promote_non_volatile(r) == PromoteResult::Purged
            {
                let unfocused = self.unfocused_since();
                let retired = self.release();
                if let Some(since) = unfocused {
                    *self = Self::ColdUnfocused { since };
                    return (RetainedEffect::None, retired);
                }
                if !synthetic_present {
                    *self = if gated {
                        Self::TbdrGate(TbdrDamageGate::Armed { spec, streak: 0 })
                    } else {
                        Self::Priming(spec)
                    };
                }
                return (RetainedEffect::PrimeDirect, retired);
            }
            return (RetainedEffect::Reuse, None);
        }
        if !eligible {
            return (RetainedEffect::None, self.release());
        }
        // Cold empty-damage synthetic presents never advance priming or allocate `"last frame"`.
        if synthetic_present && self.as_allocated().is_none() {
            return (RetainedEffect::PrimeDirect, None);
        }
        // Same geometry but upgraded usage (TEXTURE_BINDING / COPY_DST): demand is already proven.
        let upgrade = self
            .as_allocated()
            .is_some_and(|r| r.matches_geometry_and_format(spec));
        let (next, effect) = if gated {
            let streak = match self {
                _ if upgrade => APPLE_TBDR_SMALL_AREA_FRAMES,
                Self::TbdrGate(TbdrDamageGate::Settled { spec: old, streak }) if *old == spec => {
                    *streak
                }
                Self::TbdrGate(TbdrDamageGate::Armed { spec: old, .. }) if *old == spec => {
                    return (RetainedEffect::PrimeDirect, None);
                }
                _ => 0,
            };
            if streak >= APPLE_TBDR_SMALL_AREA_FRAMES {
                (
                    Self::TbdrGate(TbdrDamageGate::Settled { spec, streak }),
                    RetainedEffect::Allocate,
                )
            } else {
                (
                    Self::TbdrGate(TbdrDamageGate::Armed { spec, streak }),
                    RetainedEffect::PrimeDirect,
                )
            }
        } else if upgrade || matches!(self, Self::Primed(old) if *old == spec) {
            (Self::Primed(spec), RetainedEffect::Allocate)
        } else {
            (Self::Priming(spec), RetainedEffect::PrimeDirect)
        };
        let retired = self.release();
        *self = next;
        (effect, retired)
    }

    #[inline]
    pub(super) fn unfocused_since(&self) -> Option<Instant> {
        match self {
            Self::ColdUnfocused { since }
            | Self::PrimingUnfocused { since, .. }
            | Self::PrimedUnfocused { since, .. } => Some(*since),
            Self::Behind { unfocused_since, .. } | Self::Current { unfocused_since, .. } => {
                *unfocused_since
            }
            Self::Cold | Self::TbdrGate(_) | Self::Priming(_) | Self::Primed(_) => None,
        }
    }

    /// Whether non-scroll partial-damage arming is suppressed while unfocused (no retained
    /// texture allocated). Unfocused scroll-blit arming (`ArmScroll`) remains allowed.
    #[inline]
    pub fn is_suppressed_unfocused(&self) -> bool {
        matches!(self, Self::ColdUnfocused { .. } | Self::PrimingUnfocused { .. } | Self::PrimedUnfocused { .. })
    }

    /// Whether the window has been continuously unfocused for at least
    /// [`UNFOCUSED_RETAINED_RELEASE_AFTER`] (`2 s`).
    #[inline]
    pub fn is_sustained_unfocused(&self, now: Instant) -> bool {
        self.unfocused_since().is_some_and(|since| {
            now.saturating_duration_since(since) >= UNFOCUSED_RETAINED_RELEASE_AFTER
        })
    }

    fn release(&mut self) -> Option<Retained> {
        match std::mem::take(self) {
            Self::Behind { retained, .. } | Self::Current { retained, .. } => Some(retained),
            _ => None,
        }
    }

    pub(super) fn release_preserving_focus(&mut self) -> Option<Retained> {
        let unfocused = self.unfocused_since();
        let retired = self.release();
        if let Some(since) = unfocused {
            *self = Self::ColdUnfocused { since };
        }
        retired
    }

    fn active_trim_due(&self, now: Instant) -> bool {
        if self.is_sustained_unfocused(now) {
            return self.as_allocated().is_some()
                || matches!(self, Self::PrimingUnfocused { .. } | Self::PrimedUnfocused { .. });
        }
        match self {
            Self::Behind { behind_since, last_partial_at, frames_since_partial, .. } => {
                *frames_since_partial >= ACTIVE_TRIM_RELEASE_FRAMES
                    || now.saturating_duration_since(*behind_since) >= ACTIVE_TRIM_BEHIND_MAX_AGE
                    || now.saturating_duration_since(*last_partial_at) >= ACTIVE_TRIM_CURRENT_MAX_AGE
            }
            Self::Current { last_partial_at, frames_since_partial, .. } => {
                *frames_since_partial >= ACTIVE_TRIM_RELEASE_FRAMES
                    || now.saturating_duration_since(*last_partial_at) >= ACTIVE_TRIM_CURRENT_MAX_AGE
            }
            _ => false,
        }
    }

    fn mark_behind(&mut self, now: impl FnOnce() -> Instant) {
        *self = match std::mem::take(self) {
            Self::Current {
                retained,
                frames_since_partial,
                last_partial_at,
                unfocused_since,
            } => Self::Behind {
                retained,
                frames: 0,
                frames_since_partial,
                behind_since: now(),
                last_partial_at,
                unfocused_since,
            },
            other => other,
        };
    }

    /// Transitions `self` using an explicit monotonic clock closure (used directly by unit tests
    /// and internally by [`Self::step_with_policy`]).
    pub fn step_with_clock(
        &mut self,
        event: RetainedEvent,
        policy: RetainedDamagePolicy,
        now: impl FnOnce() -> Instant,
    ) -> (RetainedEffect, Option<Retained>) {
        match event {
            RetainedEvent::Arm { spec, armed_pixels, synthetic_present } => {
                if self.is_suppressed_unfocused() {
                    return (RetainedEffect::None, None);
                }
                if let Some(since) = self.unfocused_since()
                    && (now().saturating_duration_since(since) >= UNFOCUSED_RETAINED_RELEASE_AFTER
                        || !self.as_allocated().is_some_and(|r| r.matches(spec)))
                {
                    return (RetainedEffect::None, self.release_preserving_focus());
                }
                return self.arm(spec, armed_pixels, false, synthetic_present, policy);
            }
            RetainedEvent::ArmScroll { spec } => {
                if let Some(since) = self.unfocused_since() {
                    if policy.exceeds_cap_for(spec.size, spec.format) {
                        return (RetainedEffect::None, self.release_preserving_focus());
                    }
                    let t = now();
                    let expired =
                        t.saturating_duration_since(since) >= UNFOCUSED_RETAINED_RELEASE_AFTER;
                    if expired {
                        let retired = self.release();
                        *self = Self::PrimingUnfocused { spec, since: t };
                        return (RetainedEffect::PrimeDirect, retired);
                    }
                    match self {
                        Self::Behind { retained, unfocused_since, .. }
                        | Self::Current { retained, unfocused_since, .. }
                            if retained.matches_scroll(spec) =>
                        {
                            if purge::promote_non_volatile(retained) == PromoteResult::Purged {
                                let retired = self.release();
                                *self = Self::PrimingUnfocused { spec, since: t };
                                return (RetainedEffect::PrimeDirect, retired);
                            }
                            *unfocused_since = Some(t);
                            return (RetainedEffect::Reuse, None);
                        }
                        Self::Behind { retained, .. } | Self::Current { retained, .. }
                            if retained.matches_geometry_and_format(spec) =>
                        {
                            let retired = self.release();
                            *self = Self::PrimedUnfocused { spec, since: t };
                            return (RetainedEffect::Allocate, retired);
                        }
                        Self::PrimedUnfocused { spec: old, .. } if *old == spec => {
                            *self = Self::PrimedUnfocused { spec, since: t };
                            return (RetainedEffect::Allocate, None);
                        }
                        _ => {
                            let retired = self.release();
                            *self = Self::PrimingUnfocused { spec, since: t };
                            return (RetainedEffect::PrimeDirect, retired);
                        }
                    }
                }
                return self.arm(spec, 0, true, false, policy);
            }
            RetainedEvent::WindowFocus { focused: true } => match self {
                Self::ColdUnfocused { .. } => *self = Self::Cold,
                Self::PrimingUnfocused { spec, .. } => *self = Self::Priming(*spec),
                Self::PrimedUnfocused { spec, .. } => *self = Self::Primed(*spec),
                Self::Behind { retained, unfocused_since, .. }
                | Self::Current { retained, unfocused_since, .. } => {
                    *unfocused_since = None;
                    if purge::promote_non_volatile(retained) == PromoteResult::Purged {
                        return (RetainedEffect::None, self.release());
                    }
                }
                Self::Cold | Self::TbdrGate(_) | Self::Priming(_) | Self::Primed(_) => {}
            },
            RetainedEvent::WindowFocus { focused: false } => {
                let t = now();
                match self {
                    Self::Cold | Self::TbdrGate(_) | Self::Priming(_) | Self::Primed(_) => {
                        *self = Self::ColdUnfocused { since: t };
                    }
                    Self::ColdUnfocused { .. }
                    | Self::PrimingUnfocused { .. }
                    | Self::PrimedUnfocused { .. } => {}
                    Self::Behind { unfocused_since, .. } | Self::Current { unfocused_since, .. } => {
                        let since = *unfocused_since.get_or_insert(t);
                        if t.saturating_duration_since(since) >= UNFOCUSED_RETAINED_RELEASE_AFTER {
                            return (RetainedEffect::None, self.release_preserving_focus());
                        }
                    }
                }
            }
            RetainedEvent::Release | RetainedEvent::IdleTrim => {
                return (RetainedEffect::None, self.release_preserving_focus());
            }
            RetainedEvent::ActiveTrim => {
                if self.active_trim_due(now()) {
                    return (RetainedEffect::None, self.release_preserving_focus());
                }
            }
            RetainedEvent::BeginDraw => self.mark_behind(now),
            RetainedEvent::FinishDraw { partial } => {
                *self = match std::mem::take(self) {
                    Self::TbdrGate(TbdrDamageGate::Armed { spec, streak }) => {
                        Self::TbdrGate(TbdrDamageGate::Settled {
                            spec,
                            streak: streak.saturating_add(1),
                        })
                    }
                    Self::Priming(spec) => Self::Primed(spec),
                    Self::PrimingUnfocused { spec, since } => {
                        Self::PrimedUnfocused { spec, since }
                    }
                    Self::Behind {
                        retained, frames_since_partial, last_partial_at, unfocused_since, ..
                    }
                    | Self::Current {
                        retained, frames_since_partial, last_partial_at, unfocused_since,
                    } if partial => {
                        let t = now();
                        let unfocused_since = policy::refresh_unfocused_on_partial(
                            unfocused_since, frames_since_partial, last_partial_at, t, UNFOCUSED_RETAINED_RELEASE_AFTER,
                        );
                        Self::Current { retained, frames_since_partial: 0, last_partial_at: t, unfocused_since }
                    }
                    Self::Behind {
                        retained, frames_since_partial, last_partial_at, unfocused_since, ..
                    }
                    | Self::Current {
                        retained, frames_since_partial, last_partial_at, unfocused_since,
                    } => Self::Current {
                        retained, frames_since_partial: frames_since_partial.saturating_add(1), last_partial_at, unfocused_since,
                    },
                    state => state,
                };
            }
            RetainedEvent::DrawFailedOrUnarmed => {
                let t = now();
                if self.is_sustained_unfocused(t) {
                    return (RetainedEffect::None, self.release_preserving_focus());
                }
                self.mark_behind(|| t);
                let Self::Behind {
                    retained,
                    frames,
                    frames_since_partial,
                    ..
                } = self
                else {
                    return (RetainedEffect::None, self.release_preserving_focus());
                };
                *frames = frames.saturating_add(1);
                if *frames >= retained.behind_release_frames(policy) {
                    return (RetainedEffect::None, self.release_preserving_focus());
                }
                retained.hazards.clear();
                *frames_since_partial = frames_since_partial.saturating_add(1);
            }
        }
        (RetainedEffect::None, None)
    }

    pub fn install(&mut self, retained: Retained) {
        let now = rune_core::time::now();
        let unfocused_since = self.unfocused_since();
        *self = Self::Behind {
            retained,
            frames: 0,
            frames_since_partial: 0,
            behind_since: now,
            last_partial_at: now,
            unfocused_since,
        };
    }

    #[inline]
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn is_allocated(&self) -> bool { matches!(self, Self::Behind { .. } | Self::Current { .. }) }
    #[inline]
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn behind_frames(&self) -> Option<u32> {
        match self { Self::Behind { frames, .. } => Some(*frames), _ => None }
    }
    #[inline]
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn frames_since_partial(&self) -> Option<u32> {
        match self {
            Self::Behind { frames_since_partial, .. } | Self::Current { frames_since_partial, .. } => Some(*frames_since_partial),
            _ => None,
        }
    }
    #[inline]
    pub fn is_current(&self) -> bool { matches!(self, Self::Current { .. }) }

    #[inline]
    pub fn priming_spec(&self) -> Option<RetainedSpec> {
        match self {
            Self::Priming(spec)
            | Self::PrimingUnfocused { spec, .. }
            | Self::TbdrGate(TbdrDamageGate::Armed { spec, .. }) => Some(*spec),
            _ => None,
        }
    }

    #[inline]
    pub fn as_current(&self) -> Option<&Retained> {
        match self {
            Self::Current { retained: r, .. } => Some(r),
            _ => None,
        }
    }

    #[inline]
    pub fn as_allocated(&self) -> Option<&Retained> {
        match self {
            Self::Behind { retained: r, .. } | Self::Current { retained: r, .. } => Some(r),
            _ => None,
        }
    }

    #[inline]
    pub fn as_allocated_mut(&mut self) -> Option<(&mut Retained, bool)> {
        match self {
            Self::Behind { retained: r, .. } => Some((r, false)),
            Self::Current { retained: r, .. } => Some((r, true)),
            _ => None,
        }
    }

    /// Takes any allocated ping-pong scroll backing texture so the caller can drop its GPU handle
    /// outside the damage mutex.
    #[inline]
    pub fn take_scroll_back(&mut self) -> Option<super::scroll_blit::ScrollBack> {
        self.as_allocated_mut()
            .and_then(|(r, _)| r.scroll_back.take())
    }

    /// Advances the idle counter on an allocated ping-pong scroll backing texture after a
    /// non-scroll armed draw (partial or whole catch-up), retiring it once
    /// [`super::SCROLL_BACK_IDLE_FRAMES`] consecutive non-scroll frames have elapsed.
    #[inline]
    pub fn tick_scroll_back_idle(&mut self) -> Option<super::scroll_blit::ScrollBack> {
        let (r, _) = self.as_allocated_mut()?;
        let back = r.scroll_back.as_mut()?;
        back.idle_frames = back.idle_frames.saturating_add(1);
        if back.idle_frames >= super::SCROLL_BACK_IDLE_FRAMES {
            r.scroll_back.take()
        } else {
            None
        }
    }

    #[inline]
    #[cfg(not(target_arch = "wasm32"))]
    pub fn target_size(&self) -> Option<(u32, u32)> {
        match self {
            Self::Cold | Self::ColdUnfocused { .. } => None,
            Self::Priming(spec)
            | Self::Primed(spec)
            | Self::PrimingUnfocused { spec, .. }
            | Self::PrimedUnfocused { spec, .. }
            | Self::TbdrGate(
                TbdrDamageGate::Armed { spec, .. } | TbdrDamageGate::Settled { spec, .. },
            ) => Some(spec.size),
            Self::Behind { retained: r, .. } | Self::Current { retained: r, .. } => {
                Some((r.texture.width(), r.texture.height()))
            }
        }
    }
}

#[cfg(test)]
#[path = "retained_tests.rs"]
mod retained_tests;
#[cfg(test)]
#[path = "unfocused_tests.rs"]
mod unfocused_tests;
