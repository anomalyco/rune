//! Explicit retention lifecycle for the full-window `"last frame"` partial-damage texture.
//!
//! Requiring two consecutive matching eligible partial-damage frames before allocating `"last frame"`
//! (`Cold -> Priming -> Primed -> Behind -> Current`) keeps sparse boot updates, single post-rest
//! notifications, and whole-frame resize/scroll bursts from allocating or pinning a full-viewport
//! GPU texture (`23.6 MiB` at 3K / `54.8 MiB` at 5K). On Apple Silicon TBDR and `wasm32` viewports
//! above `8 MiB` (`<= 32 MiB`), `TbdrDamageGate` further requires `8` consecutive small-area
//! (`<= 20%` viewport) frames before allocating and drops `Behind` after `30` consecutive whole or
//! large-area frames.

use super::hazards::RetainedHazards;

mod blit;
mod policy;
pub use self::blit::{Blit, Clear};
pub use self::policy::{
    LOW_FILL_RATE_UMA_GATE_MIN_BYTES, RetainedDamagePolicy,
    is_intel_pre_xe_integrated_device_id, is_low_fill_rate_uma,
};

/// Whether this build targets an Apple Silicon TBDR GPU (`aarch64` macOS/iOS, excluding
/// `x86_64` Intel/AMD Macs).
pub const IS_APPLE_SILICON_TBDR: bool = cfg!(all(target_vendor = "apple", target_arch = "aarch64"));

/// Whether this build enables the conservative TBDR retained-damage gate (`> 32 MiB` bypass,
/// `> 8 MiB` 8-frame `<= 20%` small-area streak gate, and 30-frame `Behind` release): active on
/// Apple Silicon TBDR GPUs and `wasm32` targets, where `3×` DPR mobile canvases exceed `8 MiB`
/// on TBDR / unified-memory GPUs.
pub const USE_TBDR_RETAINED_GATE: bool =
    cfg!(any(all(target_vendor = "apple", target_arch = "aarch64"), target_arch = "wasm32"));
const _: () = assert!(!IS_APPLE_SILICON_TBDR || USE_TBDR_RETAINED_GATE);

/// Maximum logical byte size (`width * height * bpp`) of the full-window `"last frame"`
/// partial-damage texture allowed on Apple Silicon TBDR GPUs (`32 MiB`).
///
/// Above this threshold (e.g., 5K Studio Displays where `5120 × 2696 × 4 B = 52.7 MiB`, or
/// 4K/5K HDR targets), allocating a second full-viewport render target costs tens of megabytes
/// of `phys_footprint` and adds a full-screen blit pass; staying `RetainedState::Cold` draws
/// whole directly into the Apple-lossless-compressed `CAMetalLayer` drawable instead.
pub const APPLE_TBDR_RETAINED_MAX_BYTES: u64 = 32 << 20;

/// Logical byte size floor (`8 MiB`) above which Apple Silicon TBDR GPUs gate `"last frame"`
/// allocation behind [`APPLE_TBDR_SMALL_AREA_FRAMES`] consecutive small-area frames
/// (`armed_pixels * 5 <= viewport_pixels`) and shorten `Behind` release to
/// [`APPLE_TBDR_BEHIND_RELEASE_FRAMES`]. Small `<= 8 MiB` popups and overlays remain on the
/// standard two-frame priming path.
pub const APPLE_TBDR_GATE_MIN_BYTES: u64 = 8 << 20;
const _: () = assert!(APPLE_TBDR_GATE_MIN_BYTES < APPLE_TBDR_RETAINED_MAX_BYTES);

/// Consecutive small-area (`<= 20%` viewport) armed frames required on Apple Silicon TBDR
/// viewports above [`APPLE_TBDR_GATE_MIN_BYTES`] before allocating `"last frame"`.
pub const APPLE_TBDR_SMALL_AREA_FRAMES: u32 = 8;
const _: () = assert!(APPLE_TBDR_SMALL_AREA_FRAMES >= 2);

/// Consecutive whole/unarmed/failed frames `RetainedState::Behind` keeps a `> 8 MiB`
/// `"last frame"` texture warm on Apple Silicon TBDR before releasing it (`0.5 s` at 60 Hz).
pub const APPLE_TBDR_BEHIND_RELEASE_FRAMES: u32 = 30;
const _: () = assert!(APPLE_TBDR_BEHIND_RELEASE_FRAMES >= 2);
const _: () = assert!(APPLE_TBDR_BEHIND_RELEASE_FRAMES <= BEHIND_RELEASE_FRAMES);

/// Tracks the clear-quad `Instance` bytes confirmed resident in `Renderer::clear_quad` via
/// [`crate::layers::descriptor::SlotMeta`] + [`crate::layers::descriptor::DescriptorCommit`].
///
/// Staged writes stay pending until the flushing `CommandEncoder` finishes on the GPU
/// (`on_submitted_work_done`), so held unsubmitted encoders, dropped encoders (`Staging::lost()`),
/// GPU errors (`GpuHost::error_gen()`), device loss, and detached renderers (`host_hooks == None`)
/// always fail closed and re-upload.
pub struct ClearQuadCache {
    fills: [crate::Instance; super::MAX_RECTS],
    len: u8,
    meta: crate::layers::descriptor::SlotMeta,
}

impl Default for ClearQuadCache {
    #[inline]
    fn default() -> Self {
        Self {
            fills: [bytemuck::Zeroable::zeroed(); super::MAX_RECTS],
            len: 0,
            meta: crate::layers::descriptor::SlotMeta::new(),
        }
    }
}

impl ClearQuadCache {
    #[inline]
    pub fn invalidate(&mut self) {
        self.len = 0;
        self.meta.invalidate();
    }

    #[inline]
    pub fn cached_len(&self) -> usize { usize::from(self.len) }

    /// Returns `true` when `fills` must be uploaded into `Renderer::clear_quad`.
    #[inline]
    pub fn needs_upload(
        &self,
        fills: &[crate::Instance],
        ctx: crate::layers::descriptor::DescriptorCtx,
    ) -> bool {
        if fills.is_empty() {
            return false;
        }
        if ctx.device_lost
            || self.len == 0
            || usize::from(self.len) < fills.len()
            || !self.meta.is_confirmed_for(ctx)
        {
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
        ctx: crate::layers::descriptor::DescriptorCtx,
        commit: &mut crate::layers::descriptor::DescriptorCommit,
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
    pub format: wgpu::TextureFormat,
    pub view_format: wgpu::TextureFormat,
    pub needs_blit: bool,
}

impl RetainedSpec {
    /// Logical texel size (`width * height * bpp`) of a retained `"last frame"` texture.
    #[inline]
    pub fn logical_bytes_for(size: (u32, u32), format: wgpu::TextureFormat) -> u64 {
        let bpp = u64::from(format.block_copy_size(None).unwrap_or(4));
        u64::from(size.0)
            .saturating_mul(u64::from(size.1))
            .saturating_mul(bpp)
    }

    /// Whether a `size` / `format` target exceeds Apple Silicon TBDR's retained-damage byte cap (`> 32 MiB`).
    #[inline]
    pub fn exceeds_apple_tbdr_cap_for(size: (u32, u32), format: wgpu::TextureFormat) -> bool {
        Self::logical_bytes_for(size, format) > APPLE_TBDR_RETAINED_MAX_BYTES
    }

    /// Whether a `size` / `format` target exceeds Apple Silicon TBDR's small-area gate floor (`> 8 MiB`).
    #[inline]
    pub fn exceeds_apple_tbdr_gate_for(size: (u32, u32), format: wgpu::TextureFormat) -> bool {
        Self::logical_bytes_for(size, format) > APPLE_TBDR_GATE_MIN_BYTES
    }

    /// Whether `armed_pixels` covers at most 20% of a `size` viewport
    /// (`armed_pixels * 5 <= viewport_pixels`) with at least one dirty pixel.
    #[inline]
    pub fn is_small_area_for(size: (u32, u32), armed_pixels: u64) -> bool {
        let viewport = u64::from(size.0).saturating_mul(u64::from(size.1));
        viewport > 0 && armed_pixels > 0 && armed_pixels.saturating_mul(5) <= viewport
    }

    /// Logical texel size (`width * height * bpp`) of this target signature.
    #[inline]
    pub fn logical_bytes(self) -> u64 {
        Self::logical_bytes_for(self.size, self.format)
    }

    /// Whether this target exceeds Apple Silicon TBDR's retained-damage byte cap (`> 32 MiB`).
    #[inline]
    pub fn exceeds_apple_tbdr_cap(self) -> bool {
        self.logical_bytes() > APPLE_TBDR_RETAINED_MAX_BYTES
    }

    /// Whether this target exceeds Apple Silicon TBDR's small-area gate floor (`> 8 MiB`).
    #[inline]
    pub fn exceeds_apple_tbdr_gate(self) -> bool {
        self.logical_bytes() > APPLE_TBDR_GATE_MIN_BYTES
    }

    /// Whether `armed_pixels` covers at most 20% of this target's viewport
    /// (`armed_pixels * 5 <= viewport_pixels`) with at least one dirty pixel.
    #[inline]
    pub fn is_small_area(self, armed_pixels: u64) -> bool {
        Self::is_small_area_for(self.size, armed_pixels)
    }
}

/// The window's allocated `"last frame"` texture and its hazard snapshot.
pub struct Retained {
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    pub view_format: wgpu::TextureFormat,
    pub blit_bind: Option<wgpu::BindGroup>,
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

    #[inline]
    fn is_gated_by(&self, policy: RetainedDamagePolicy) -> bool {
        policy.gates_target_for(
            (self.texture.width(), self.texture.height()),
            self.texture.format(),
        )
    }
}

/// Consecutive whole/unarmed/failed frames `RetainedState::Behind` keeps the full-window
/// `"last frame"` texture warm before releasing it and returning to `RetainedState::Cold`
/// (`3 s` at 120 Hz, avoiding allocation churn across brief resizes or scroll bursts).
pub const BEHIND_RELEASE_FRAMES: u32 = 360;
const _: () = assert!(BEHIND_RELEASE_FRAMES >= 2);

/// Drawn frames without a `KeptDraw::Partial` draw before periodic active soft trim
/// (`Renderer::trim_unused`) releases `RetainedState::Current`/`Behind` (`3 s` at 120 Hz).
pub const ACTIVE_TRIM_RELEASE_FRAMES: u32 = BEHIND_RELEASE_FRAMES;
const _: () = assert!(ACTIVE_TRIM_RELEASE_FRAMES >= 2);

/// Explicit small-area streak gate for Apple Silicon TBDR viewports exceeding
/// [`APPLE_TBDR_GATE_MIN_BYTES`] (`> 8 MiB`, `<= 32 MiB`).
///
/// Tracks consecutive matching small-area (`armed_pixels * 5 <= viewport_pixels`) frames drawn
/// whole directly to the presentation drawable without allocating `"last frame"`. Any
/// whole-frame, failed, resized, or `> 20%` dirty draw resets the gate to [`RetainedState::Cold`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TbdrDamageGate {
    /// A small-area frame is currently armed for `spec` with `streak` prior consecutive matching
    /// small-area frames completed (`0..APPLE_TBDR_SMALL_AREA_FRAMES`); draws directly without
    /// allocating `"last frame"`.
    Armed { spec: RetainedSpec, streak: u32 },
    /// `streak` consecutive matching small-area frames completed cleanly
    /// (`1..=APPLE_TBDR_SMALL_AREA_FRAMES`); at `APPLE_TBDR_SMALL_AREA_FRAMES`, the next matching
    /// small-area arm returns [`RetainedEffect::Allocate`].
    Settled { spec: RetainedSpec, streak: u32 },
}

/// Explicit retention state machine for `"last frame"`.
#[derive(Default)]
pub enum RetainedState {
    /// No retained texture allocated and no preceding eligible partial-damage frame.
    #[default]
    Cold,
    /// Apple Silicon TBDR `> 8 MiB` small-area streak gate awaiting
    /// [`APPLE_TBDR_SMALL_AREA_FRAMES`] consecutive `<= 20%` dirty frames before allocating.
    TbdrGate(TbdrDamageGate),
    /// First eligible partial-damage frame is armed for `spec` (not yet drawn); renders whole
    /// directly to the presentation drawable without allocating `"last frame"`.
    Priming(RetainedSpec),
    /// One consecutive eligible partial-damage frame completed for `spec`; a second consecutive
    /// matching arm allocates `"last frame"` and catches it up whole.
    Primed(RetainedSpec),
    /// `"last frame"` is allocated, but its pixels lag the last presented frame; the next armed
    /// draw catches it up whole and promotes to [`Self::Current`]. `frames` counts consecutive
    /// whole/unarmed/failed draws since leaving `Current` (reaching [`BEHIND_RELEASE_FRAMES`], or
    /// [`APPLE_TBDR_BEHIND_RELEASE_FRAMES`] for `> 8 MiB` Apple Silicon TBDR targets, drops the
    /// texture and returns to [`Self::Cold`]); `frames_since_partial` counts drawn frames
    /// elapsed since allocation or the last `KeptDraw::Partial` draw.
    Behind {
        retained: Retained,
        frames: u32,
        frames_since_partial: u32,
    },
    /// `"last frame"` is allocated and matches the last presented frame, so the next armed draw
    /// redraws only the dirty rectangles (`KeptDraw::Partial`). `frames_since_partial` counts
    /// drawn frames elapsed since allocation or the last `KeptDraw::Partial` draw; periodic
    /// active trim (`RetainedEvent::ActiveTrim`) releases it at [`ACTIVE_TRIM_RELEASE_FRAMES`].
    Current {
        retained: Retained,
        frames_since_partial: u32,
    },
}

/// Events driving [`RetainedState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetainedEvent {
    /// A partial-damage frame is being armed for `spec` covering `armed_pixels` target pixels.
    Arm { spec: RetainedSpec, armed_pixels: u64 },
    /// An armed draw is beginning GPU encoding (demotes `Current` to `Behind` until completion so
    /// a mid-draw panic leaves the next frame to catch up whole).
    BeginDraw,
    /// An armed draw finished encoding cleanly (`partial`: `true` for `KeptDraw::Partial`,
    /// `false` for whole catch-up or priming draws).
    FinishDraw { partial: bool },
    /// The frame drew whole (unarmed), aborted on a hazard/clear/size mismatch, or recovered from
    /// a poisoned damage lock.
    DrawFailedOrUnarmed,
    /// Visible idle rest (`Renderer::give_back(false)`): releases `Current`/`Behind` and resets
    /// priming to `Cold` across all platforms without blocking on GPU work.
    IdleTrim,
    /// Periodic active soft trim (`Renderer::trim_unused`): releases `Current`/`Behind` once
    /// `frames_since_partial >= ACTIVE_TRIM_RELEASE_FRAMES` drawn frames have elapsed without a
    /// `KeptDraw::Partial` draw.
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

    /// Like [`Self::step`], with an explicit `apple_tbdr` switch so unit tests can verify the
    /// TBDR `> 32 MiB` cap, `> 8 MiB` small-area gate, and 30-frame `Behind` release (active on
    /// Apple Silicon TBDR and `wasm32`) on every platform.
    pub fn step_with_apple_tbdr(
        &mut self,
        event: RetainedEvent,
        apple_tbdr: bool,
    ) -> (RetainedEffect, Option<Retained>) {
        self.step_with_policy(
            event,
            if apple_tbdr {
                RetainedDamagePolicy::AppleTbdr
            } else {
                RetainedDamagePolicy::Standard
            },
        )
    }

    /// Transitions `self` on `event` under an explicit [`RetainedDamagePolicy`] (`Standard`,
    /// `AppleTbdr`, or `LowFillRateUma`).
    pub fn step_with_policy(
        &mut self,
        event: RetainedEvent,
        policy: RetainedDamagePolicy,
    ) -> (RetainedEffect, Option<Retained>) {
        let prev = std::mem::take(self);
        if let RetainedEvent::Arm { spec, armed_pixels } = event {
            if policy.exceeds_cap_for(spec.size, spec.format) {
                let retired = match prev {
                    Self::Behind { retained: r, .. } | Self::Current { retained: r, .. } => Some(r),
                    Self::Cold | Self::TbdrGate(_) | Self::Priming(_) | Self::Primed(_) => None,
                };
                *self = Self::Cold;
                return (RetainedEffect::None, retired);
            }
            if policy.gates_target_for(spec.size, spec.format) {
                let (next, effect, retired) = step_apple_tbdr_gated_arm(prev, spec, armed_pixels);
                *self = next;
                return (effect, retired);
            }
        }
        let (next, effect, retired) = match (prev, event) {
            (
                Self::Cold | Self::TbdrGate(_) | Self::Priming(_),
                RetainedEvent::Arm { spec, .. },
            ) => (Self::Priming(spec), RetainedEffect::PrimeDirect, None),
            (Self::Primed(prev_spec), RetainedEvent::Arm { spec, .. }) if prev_spec == spec => {
                (Self::Primed(prev_spec), RetainedEffect::Allocate, None)
            }
            (Self::Primed(_), RetainedEvent::Arm { spec, .. }) => {
                (Self::Priming(spec), RetainedEffect::PrimeDirect, None)
            }
            (
                Self::Behind { retained: r, frames, frames_since_partial },
                RetainedEvent::Arm { spec, .. },
            ) if r.matches(spec) => (
                Self::Behind { retained: r, frames, frames_since_partial },
                RetainedEffect::Reuse,
                None,
            ),
            (
                Self::Current { retained: r, frames_since_partial },
                RetainedEvent::Arm { spec, .. },
            ) if r.matches(spec) => (
                Self::Current { retained: r, frames_since_partial },
                RetainedEffect::Reuse,
                None,
            ),
            (
                Self::Behind { retained: r, .. } | Self::Current { retained: r, .. },
                RetainedEvent::Arm { spec, .. },
            ) if r.matches_geometry_and_format(spec) => {
                // Geometry and format match; only `needs_blit` upgraded to require
                // `TEXTURE_BINDING`. Consecutive partial-damage demand is already proven.
                (Self::Primed(spec), RetainedEffect::Allocate, Some(r))
            }
            (
                Self::Behind { retained: r, .. } | Self::Current { retained: r, .. },
                RetainedEvent::Arm { spec, .. },
            ) => {
                // Viewport size or format changed: retire the stale texture and wait for two
                // consecutive matching partial frames at the new geometry before reallocating.
                (Self::Priming(spec), RetainedEffect::PrimeDirect, Some(r))
            }
            (Self::Current { retained: r, frames_since_partial }, RetainedEvent::BeginDraw) => (
                Self::Behind { retained: r, frames: 0, frames_since_partial },
                RetainedEffect::None,
                None,
            ),
            (state, RetainedEvent::BeginDraw) => (state, RetainedEffect::None, None),
            (
                Self::TbdrGate(TbdrDamageGate::Armed { spec, streak }),
                RetainedEvent::FinishDraw { .. },
            ) => (
                Self::TbdrGate(TbdrDamageGate::Settled {
                    spec,
                    streak: streak.saturating_add(1),
                }),
                RetainedEffect::None,
                None,
            ),
            (Self::Priming(spec), RetainedEvent::FinishDraw { .. }) => {
                (Self::Primed(spec), RetainedEffect::None, None)
            }
            (
                Self::Behind { retained: r, frames_since_partial, .. },
                RetainedEvent::FinishDraw { partial },
            ) => {
                let next_fsp = if partial { 0 } else { frames_since_partial.saturating_add(1) };
                (
                    Self::Current { retained: r, frames_since_partial: next_fsp },
                    RetainedEffect::None,
                    None,
                )
            }
            (state, RetainedEvent::FinishDraw { .. }) => (state, RetainedEffect::None, None),
            (
                Self::Cold | Self::TbdrGate(_) | Self::Priming(_) | Self::Primed(_),
                RetainedEvent::DrawFailedOrUnarmed,
            ) => (Self::Cold, RetainedEffect::None, None),
            (
                Self::Current { retained: mut r, frames_since_partial },
                RetainedEvent::DrawFailedOrUnarmed,
            ) => {
                r.hazards.clear();
                (
                    Self::Behind {
                        retained: r,
                        frames: 1,
                        frames_since_partial: frames_since_partial.saturating_add(1),
                    },
                    RetainedEffect::None,
                    None,
                )
            }
            (
                Self::Behind { retained: mut r, frames, frames_since_partial },
                RetainedEvent::DrawFailedOrUnarmed,
            ) => {
                let release_frames = if r.is_gated_by(policy) {
                    APPLE_TBDR_BEHIND_RELEASE_FRAMES
                } else {
                    BEHIND_RELEASE_FRAMES
                };
                let next_frames = frames.saturating_add(1);
                if next_frames >= release_frames {
                    (Self::Cold, RetainedEffect::None, Some(r))
                } else {
                    r.hazards.clear();
                    (
                        Self::Behind {
                            retained: r,
                            frames: next_frames,
                            frames_since_partial: frames_since_partial.saturating_add(1),
                        },
                        RetainedEffect::None,
                        None,
                    )
                }
            }
            (
                Self::Behind { retained: r, .. } | Self::Current { retained: r, .. },
                RetainedEvent::Release | RetainedEvent::IdleTrim,
            ) => (Self::Cold, RetainedEffect::None, Some(r)),
            (
                Self::Cold | Self::TbdrGate(_) | Self::Priming(_) | Self::Primed(_),
                RetainedEvent::Release | RetainedEvent::IdleTrim,
            ) => (Self::Cold, RetainedEffect::None, None),
            (
                Self::Current { retained: r, frames_since_partial }
                | Self::Behind { retained: r, frames_since_partial, .. },
                RetainedEvent::ActiveTrim,
            ) if frames_since_partial >= ACTIVE_TRIM_RELEASE_FRAMES => {
                (Self::Cold, RetainedEffect::None, Some(r))
            }
            (state, RetainedEvent::ActiveTrim) => (state, RetainedEffect::None, None),
        };
        *self = next;
        (effect, retired)
    }

    pub fn install(&mut self, retained: Retained) {
        *self = Self::Behind { retained, frames: 0, frames_since_partial: 0 };
    }

    #[inline]
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn is_allocated(&self) -> bool {
        matches!(self, Self::Behind { .. } | Self::Current { .. })
    }

    #[inline]
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn behind_frames(&self) -> Option<u32> {
        match self {
            Self::Behind { frames, .. } => Some(*frames),
            Self::Cold
            | Self::TbdrGate(_)
            | Self::Priming(_)
            | Self::Primed(_)
            | Self::Current { .. } => None,
        }
    }

    #[inline]
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn frames_since_partial(&self) -> Option<u32> {
        match self {
            Self::Behind { frames_since_partial, .. }
            | Self::Current { frames_since_partial, .. } => Some(*frames_since_partial),
            Self::Cold | Self::TbdrGate(_) | Self::Priming(_) | Self::Primed(_) => None,
        }
    }

    #[inline]
    pub fn is_current(&self) -> bool {
        matches!(self, Self::Current { .. })
    }

    #[inline]
    pub fn priming_spec(&self) -> Option<RetainedSpec> {
        match self {
            Self::Priming(spec) | Self::TbdrGate(TbdrDamageGate::Armed { spec, .. }) => Some(*spec),
            Self::Cold
            | Self::TbdrGate(TbdrDamageGate::Settled { .. })
            | Self::Primed(_)
            | Self::Behind { .. }
            | Self::Current { .. } => None,
        }
    }

    #[inline]
    pub fn as_current(&self) -> Option<&Retained> {
        match self {
            Self::Current { retained: r, .. } => Some(r),
            Self::Cold
            | Self::TbdrGate(_)
            | Self::Priming(_)
            | Self::Primed(_)
            | Self::Behind { .. } => None,
        }
    }

    #[inline]
    pub fn as_allocated(&self) -> Option<&Retained> {
        match self {
            Self::Behind { retained: r, .. } | Self::Current { retained: r, .. } => Some(r),
            Self::Cold | Self::TbdrGate(_) | Self::Priming(_) | Self::Primed(_) => None,
        }
    }

    #[inline]
    pub fn as_allocated_mut(&mut self) -> Option<(&mut Retained, bool)> {
        match self {
            Self::Behind { retained: r, .. } => Some((r, false)),
            Self::Current { retained: r, .. } => Some((r, true)),
            Self::Cold | Self::TbdrGate(_) | Self::Priming(_) | Self::Primed(_) => None,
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
    /// non-scroll partial frame, retiring it once [`super::SCROLL_BACK_IDLE_FRAMES`] consecutive
    /// non-scroll frames have elapsed.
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
            Self::Cold => None,
            Self::Priming(spec)
            | Self::Primed(spec)
            | Self::TbdrGate(
                TbdrDamageGate::Armed { spec, .. } | TbdrDamageGate::Settled { spec, .. },
            ) => Some(spec.size),
            Self::Behind { retained: r, .. } | Self::Current { retained: r, .. } => {
                Some((r.texture.width(), r.texture.height()))
            }
        }
    }
}

/// Handles `RetainedEvent::Arm` for Apple Silicon TBDR viewports exceeding
/// [`APPLE_TBDR_GATE_MIN_BYTES`] (`> 8 MiB`, `<= 32 MiB`): requires
/// [`APPLE_TBDR_SMALL_AREA_FRAMES`] consecutive matching small-area (`<= 20%` viewport) frames
/// before allocating `"last frame"`, and resets unallocated gating states to [`RetainedState::Cold`]
/// on any `> 20%` dirty frame.
fn step_apple_tbdr_gated_arm(
    prev: RetainedState,
    spec: RetainedSpec,
    armed_pixels: u64,
) -> (RetainedState, RetainedEffect, Option<Retained>) {
    if !spec.is_small_area(armed_pixels) {
        return match prev {
            RetainedState::Behind { retained: r, frames, frames_since_partial }
                if r.matches(spec) =>
            {
                (
                    RetainedState::Behind { retained: r, frames, frames_since_partial },
                    RetainedEffect::None,
                    None,
                )
            }
            RetainedState::Current { retained: r, frames_since_partial } if r.matches(spec) => (
                RetainedState::Current { retained: r, frames_since_partial },
                RetainedEffect::None,
                None,
            ),
            RetainedState::Behind { retained: r, .. }
            | RetainedState::Current { retained: r, .. } => {
                (RetainedState::Cold, RetainedEffect::None, Some(r))
            }
            RetainedState::Cold
            | RetainedState::TbdrGate(_)
            | RetainedState::Priming(_)
            | RetainedState::Primed(_) => (RetainedState::Cold, RetainedEffect::None, None),
        };
    }

    match prev {
        RetainedState::TbdrGate(TbdrDamageGate::Armed { spec: prev_spec, streak })
            if prev_spec == spec =>
        {
            (
                RetainedState::TbdrGate(TbdrDamageGate::Armed { spec, streak }),
                RetainedEffect::PrimeDirect,
                None,
            )
        }
        RetainedState::TbdrGate(TbdrDamageGate::Settled { spec: prev_spec, streak })
            if prev_spec == spec && streak >= APPLE_TBDR_SMALL_AREA_FRAMES =>
        {
            (
                RetainedState::TbdrGate(TbdrDamageGate::Settled { spec, streak }),
                RetainedEffect::Allocate,
                None,
            )
        }
        RetainedState::TbdrGate(TbdrDamageGate::Settled { spec: prev_spec, streak })
            if prev_spec == spec =>
        {
            (
                RetainedState::TbdrGate(TbdrDamageGate::Armed { spec, streak }),
                RetainedEffect::PrimeDirect,
                None,
            )
        }
        RetainedState::Cold
        | RetainedState::TbdrGate(_)
        | RetainedState::Priming(_)
        | RetainedState::Primed(_) => (
            RetainedState::TbdrGate(TbdrDamageGate::Armed { spec, streak: 0 }),
            RetainedEffect::PrimeDirect,
            None,
        ),
        RetainedState::Behind { retained: r, frames, frames_since_partial } if r.matches(spec) => (
            RetainedState::Behind { retained: r, frames, frames_since_partial },
            RetainedEffect::Reuse,
            None,
        ),
        RetainedState::Current { retained: r, frames_since_partial } if r.matches(spec) => (
            RetainedState::Current { retained: r, frames_since_partial },
            RetainedEffect::Reuse,
            None,
        ),
        RetainedState::Behind { retained: r, .. } | RetainedState::Current { retained: r, .. }
            if r.matches_geometry_and_format(spec) =>
        {
            (
                RetainedState::TbdrGate(TbdrDamageGate::Settled {
                    spec,
                    streak: APPLE_TBDR_SMALL_AREA_FRAMES,
                }),
                RetainedEffect::Allocate,
                Some(r),
            )
        }
        RetainedState::Behind { retained: r, .. } | RetainedState::Current { retained: r, .. } => (
            RetainedState::TbdrGate(TbdrDamageGate::Armed { spec, streak: 0 }),
            RetainedEffect::PrimeDirect,
            Some(r),
        ),
    }
}

#[cfg(test)]
#[path = "retained_tests.rs"]
mod retained_tests;
