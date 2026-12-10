//! Explicit retention lifecycle for the full-window `"last frame"` partial-damage texture.
//!
//! Requiring two consecutive matching eligible partial-damage frames before allocating `"last frame"`
//! (`Cold -> Priming -> Primed -> Behind -> Current`) keeps sparse boot updates, single post-rest
//! notifications, and whole-frame resize/scroll bursts from allocating or pinning a full-viewport
//! GPU texture (`23.6 MiB` at 3K / `54.8 MiB` at 5K).

use super::BLIT_WGSL;
use super::hazards::RetainedHazards;
use crate::pipelines;

/// Fullscreen transparent-clear shader (`blend: None`, clipped to the active scissor rect) so
/// transparent surfaces (`clear == [0.0; 4]`, e.g. overlays) can clear damaged rects in the
/// retained frame without blending over the previous frame's pixels.
const CLEAR_WGSL: &str = r#"
@vertex fn vs(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let points = array(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    return vec4(points[index], 0.0, 1.0);
}
@fragment fn fs() -> @location(0) vec4<f32> {
    return vec4<f32>(0.0, 0.0, 0.0, 0.0);
}
"#;

/// Cached fullscreen blit pipeline for targets without `COPY_DST` or preferring render-pass blit.
pub struct Blit {
    pub layout: wgpu::BindGroupLayout,
    pub pipeline: wgpu::RenderPipeline,
    pub format: wgpu::TextureFormat,
}

impl Blit {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let cache = pipelines::cache::for_device(device);
        let mut base_missing = false;
        let mut base = cache.as_ref().and_then(|c| c.get_damage_blit_base()).unwrap_or_else(|| {
            base_missing = true;
            let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("damage blit source"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0, visibility: wgpu::ShaderStages::FRAGMENT, count: None,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2, multisampled: false,
                    },
                }],
            });
            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("damage blit"), bind_group_layouts: &[Some(&layout)], immediate_size: 0,
            });
            pipelines::cache::DamageBlitBase { layout, pipeline_layout, module: None }
        });
        let pipeline = cache.as_ref().and_then(|c| c.get_damage_blit(format)).unwrap_or_else(|| {
            let m = base.module.get_or_insert_with(|| {
                base_missing = false;
                let m = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("damage blit"), source: wgpu::ShaderSource::Wgsl(BLIT_WGSL.into()) });
                if let Some(c) = &cache { c.put_damage_blit_base(pipelines::cache::DamageBlitBase { layout: base.layout.clone(), pipeline_layout: base.pipeline_layout.clone(), module: Some(m.clone()) }); }
                m
            });
            let p = pipelines::fullscreen::fullscreen_pipeline(device, pipelines::fullscreen::FullscreenPipeline::new("damage blit", &base.pipeline_layout, m, m, format));
            if let Some(c) = &cache { c.put_damage_blit(format, p.clone()); }
            p
        });
        if base_missing && let Some(c) = &cache { c.put_damage_blit_base(base.clone()); }
        Self { layout: base.layout, pipeline, format }
    }

    pub fn bind(&self, device: &wgpu::Device, view: &wgpu::TextureView) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("damage blit source"),
            layout: &self.layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(view),
            }],
        })
    }
}

/// Cached fullscreen transparent-clear pipeline (`blend: None`, scissor-clipped) for
/// translucent targets (`clear == [0.0; 4]`).
pub struct Clear {
    pub pipeline: wgpu::RenderPipeline,
    pub format: wgpu::TextureFormat,
}

impl Clear {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let cache = pipelines::cache::for_device(device);
        let pipeline = cache.as_ref().and_then(|c| c.get_damage_clear(format)).unwrap_or_else(|| {
            let mut base = cache.as_ref().and_then(|c| c.get_damage_clear_base()).unwrap_or_else(|| {
                let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("damage clear transparent"), bind_group_layouts: &[], immediate_size: 0 });
                pipelines::cache::DamageClearBase { pipeline_layout, module: None }
            });
            let m = base.module.get_or_insert_with(|| {
                let m = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("damage clear transparent"), source: wgpu::ShaderSource::Wgsl(CLEAR_WGSL.into()) });
                if let Some(c) = &cache { c.put_damage_clear_base(pipelines::cache::DamageClearBase { pipeline_layout: base.pipeline_layout.clone(), module: Some(m.clone()) }); }
                m
            });
            let p = pipelines::fullscreen::fullscreen_pipeline(device, pipelines::fullscreen::FullscreenPipeline::new("damage clear transparent", &base.pipeline_layout, m, m, format));
            if let Some(c) = &cache { c.put_damage_clear(format, p.clone()); }
            p
        });
        Self { pipeline, format }
    }
}

/// Whether this build targets an Apple Silicon TBDR GPU (`aarch64` macOS/iOS, excluding
/// `x86_64` Intel/AMD Macs).
pub const IS_APPLE_SILICON_TBDR: bool = cfg!(all(target_vendor = "apple", target_arch = "aarch64"));

/// Maximum logical byte size (`width * height * bpp`) of the full-window `"last frame"`
/// partial-damage texture allowed on Apple Silicon TBDR GPUs (`32 MiB`).
///
/// Above this threshold (e.g., 5K Studio Displays where `5120 × 2696 × 4 B = 52.7 MiB`, or
/// 4K/5K HDR targets), allocating a second full-viewport render target costs tens of megabytes
/// of `phys_footprint` and adds a full-screen blit pass; staying `RetainedState::Cold` draws
/// whole directly into the Apple-lossless-compressed `CAMetalLayer` drawable instead. Laptop
/// displays (`<= 32 MiB`, e.g., `2560 × 1664 × 4 B = 16.3 MiB`, `2880 × 1864 × 4 B = 20.5 MiB`,
/// `3024 × 1964 × 4 B = 22.7 MiB`) keep battery-saving partial damage intact.
pub const APPLE_TBDR_RETAINED_MAX_BYTES: u64 = 32 << 20;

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
}

/// The window's allocated `"last frame"` texture and its hazard snapshot.
pub struct Retained {
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    pub view_format: wgpu::TextureFormat,
    pub blit_bind: Option<wgpu::BindGroup>,
    pub hazards: RetainedHazards,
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

/// Explicit retention state machine for `"last frame"`.
#[derive(Default)]
pub enum RetainedState {
    /// No retained texture allocated and no preceding eligible partial-damage frame.
    #[default]
    Cold,
    /// First eligible partial-damage frame is armed for `spec` (not yet drawn); renders whole
    /// directly to the presentation drawable without allocating `"last frame"`.
    Priming(RetainedSpec),
    /// One consecutive eligible partial-damage frame completed for `spec`; a second consecutive
    /// matching arm allocates `"last frame"` and catches it up whole.
    Primed(RetainedSpec),
    /// `"last frame"` is allocated, but its pixels lag the last presented frame; the next armed
    /// draw catches it up whole and promotes to [`Self::Current`]. `frames` counts consecutive
    /// whole/unarmed/failed draws since leaving `Current` (reaching [`BEHIND_RELEASE_FRAMES`]
    /// drops the texture and returns to [`Self::Cold`]); `frames_since_partial` counts drawn
    /// frames elapsed since allocation or the last `KeptDraw::Partial` draw.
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
    /// A partial-damage frame is being armed for `spec`.
    Arm(RetainedSpec),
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
    /// Transitions `self` on `event`, returning the next caller effect together with any retired
    /// `Retained` GPU handle so the caller can drop GPU resources outside the damage mutex.
    pub fn step(&mut self, event: RetainedEvent) -> (RetainedEffect, Option<Retained>) {
        self.step_with_apple_tbdr(event, IS_APPLE_SILICON_TBDR)
    }

    /// Like [`Self::step`], with an explicit `apple_tbdr` switch so unit tests can verify the
    /// Apple Silicon TBDR `> 32 MiB` retained-damage bypass on every platform.
    pub fn step_with_apple_tbdr(
        &mut self,
        event: RetainedEvent,
        apple_tbdr: bool,
    ) -> (RetainedEffect, Option<Retained>) {
        let prev = std::mem::take(self);
        if apple_tbdr
            && let RetainedEvent::Arm(spec) = event
            && spec.exceeds_apple_tbdr_cap()
        {
            let retired = match prev {
                Self::Behind { retained: r, .. } | Self::Current { retained: r, .. } => Some(r),
                Self::Cold | Self::Priming(_) | Self::Primed(_) => None,
            };
            *self = Self::Cold;
            return (RetainedEffect::None, retired);
        }
        let (next, effect, retired) = match (prev, event) {
            (Self::Cold | Self::Priming(_), RetainedEvent::Arm(spec)) => {
                (Self::Priming(spec), RetainedEffect::PrimeDirect, None)
            }
            (Self::Primed(prev_spec), RetainedEvent::Arm(spec)) if prev_spec == spec => {
                (Self::Primed(prev_spec), RetainedEffect::Allocate, None)
            }
            (Self::Primed(_), RetainedEvent::Arm(spec)) => {
                (Self::Priming(spec), RetainedEffect::PrimeDirect, None)
            }
            (
                Self::Behind { retained: r, frames, frames_since_partial },
                RetainedEvent::Arm(spec),
            ) if r.matches(spec) => (
                Self::Behind { retained: r, frames, frames_since_partial },
                RetainedEffect::Reuse,
                None,
            ),
            (
                Self::Current { retained: r, frames_since_partial },
                RetainedEvent::Arm(spec),
            ) if r.matches(spec) => (
                Self::Current { retained: r, frames_since_partial },
                RetainedEffect::Reuse,
                None,
            ),
            (
                Self::Behind { retained: r, .. } | Self::Current { retained: r, .. },
                RetainedEvent::Arm(spec),
            ) if r.matches_geometry_and_format(spec) => {
                // Geometry and format match; only `needs_blit` upgraded to require
                // `TEXTURE_BINDING`. Consecutive partial-damage demand is already proven.
                (Self::Primed(spec), RetainedEffect::Allocate, Some(r))
            }
            (
                Self::Behind { retained: r, .. } | Self::Current { retained: r, .. },
                RetainedEvent::Arm(spec),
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
                Self::Cold | Self::Priming(_) | Self::Primed(_),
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
                let next_frames = frames.saturating_add(1);
                if next_frames >= BEHIND_RELEASE_FRAMES {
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
                Self::Cold | Self::Priming(_) | Self::Primed(_),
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
            Self::Cold | Self::Priming(_) | Self::Primed(_) | Self::Current { .. } => None,
        }
    }

    #[inline]
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn frames_since_partial(&self) -> Option<u32> {
        match self {
            Self::Behind { frames_since_partial, .. }
            | Self::Current { frames_since_partial, .. } => Some(*frames_since_partial),
            Self::Cold | Self::Priming(_) | Self::Primed(_) => None,
        }
    }

    #[inline]
    pub fn is_current(&self) -> bool {
        matches!(self, Self::Current { .. })
    }

    #[inline]
    pub fn priming_spec(&self) -> Option<RetainedSpec> {
        match self {
            Self::Priming(spec) => Some(*spec),
            Self::Cold | Self::Primed(_) | Self::Behind { .. } | Self::Current { .. } => None,
        }
    }

    #[inline]
    pub fn as_current(&self) -> Option<&Retained> {
        match self {
            Self::Current { retained: r, .. } => Some(r),
            Self::Cold | Self::Priming(_) | Self::Primed(_) | Self::Behind { .. } => None,
        }
    }

    #[inline]
    pub fn as_allocated(&self) -> Option<&Retained> {
        match self {
            Self::Behind { retained: r, .. } | Self::Current { retained: r, .. } => Some(r),
            Self::Cold | Self::Priming(_) | Self::Primed(_) => None,
        }
    }

    #[inline]
    pub fn as_allocated_mut(&mut self) -> Option<(&mut Retained, bool)> {
        match self {
            Self::Behind { retained: r, .. } => Some((r, false)),
            Self::Current { retained: r, .. } => Some((r, true)),
            Self::Cold | Self::Priming(_) | Self::Primed(_) => None,
        }
    }

    #[inline]
    #[cfg(not(target_arch = "wasm32"))]
    pub fn target_size(&self) -> Option<(u32, u32)> {
        match self {
            Self::Cold => None,
            Self::Priming(spec) | Self::Primed(spec) => Some(spec.size),
            Self::Behind { retained: r, .. } | Self::Current { retained: r, .. } => {
                Some((r.texture.width(), r.texture.height()))
            }
        }
    }
}
