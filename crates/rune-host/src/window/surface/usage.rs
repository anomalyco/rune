//! Metal surface usage selection and lazy `COPY_SRC` upgrade state machine.
//!
//! On Apple Metal (both Rune's native backend and `wgpu-hal`'s Metal backend), a `CAMetalLayer`
//! enables `framebufferOnly = YES` — unlocking Apple Silicon lossless framebuffer compression
//! (AFBC) and lower memory bandwidth — only when `SurfaceConfiguration.usage` is strictly
//! `TextureUsages::RENDER_ATTACHMENT`.
//!
//! - `COPY_DST` is always omitted on Metal because `render::damage_restore_via_copy` already
//!   routes partial-damage restore through the fullscreen exact-texel `Blit` render pipeline to
//!   avoid the AGX blit-encoder pool (#4136).
//! - `COPY_SRC` is omitted initially and lazily enabled only when a frame needs mid-frame
//!   backdrop sampling (`El::backdrop_blur` or `El::effect_backdrop(true)`) or a staged frame
//!   capture (`Tx::capture_frame*` / inspector snap) directly from the presentation drawable.
//!   After [`COPY_SRC_IDLE_FRAMES`] consecutive presented frames without `COPY_SRC` demand, the
//!   surface reverts to `RENDER_ATTACHMENT` before the next drawable acquisition (#4388).

use crate::machine::Effects;

/// Consecutive presented frames without drawable `COPY_SRC` demand before a Metal surface
/// downgrades back to `TextureUsages::RENDER_ATTACHMENT` (`CAMetalLayer.framebufferOnly = YES`),
/// matching `render::pass::BACKDROP_IDLE_FRAMES` (~0.5 s at 120 Hz, 1 s at 60 Hz) so intermittent
/// screenshots or transient blur overlays do not thrash `CAMetalLayer`'s drawable pool.
#[cfg_attr(not(any(test, feature = "test-hooks", target_vendor = "apple")), allow(dead_code))]
#[doc(hidden)] pub const COPY_SRC_IDLE_FRAMES: u32 = 60;

/// Picks the initial [`wgpu::SurfaceConfiguration::usage`] for `backend` given `caps_usages`.
///
/// Metal surfaces start at `RENDER_ATTACHMENT` alone (omitting dead `COPY_DST` and deferring
/// `COPY_SRC` until needed) so `CAMetalLayer.framebufferOnly` stays `true`. Every other backend
/// keeps the eager `COPY_SRC | COPY_DST` bits advertised by `caps_usages`.
#[inline]
#[doc(hidden)] pub const fn initial_surface_usage(
    caps_usages: rune_gpu::TextureUsages,
    backend: rune_gpu::Backend,
) -> rune_gpu::TextureUsages {
    if matches!(backend, rune_gpu::Backend::Metal) {
        return rune_gpu::TextureUsages::RENDER_ATTACHMENT;
    }
    rune_gpu::TextureUsages::RENDER_ATTACHMENT
        .union(caps_usages.intersection(rune_gpu::TextureUsages::COPY_SRC))
        .union(caps_usages.intersection(rune_gpu::TextureUsages::COPY_DST))
}

/// Whether any instance in `instances` can split the main surface render pass to copy from the
/// presentation drawable (`ActivePass::split`): a visible `El::backdrop_blur` inside `viewport`,
/// or an `El::effect_backdrop(true)` slot when a custom compositor is attached (without a
/// compositor, `Renderer::draw` only opens a splittable owned pass when a backdrop blur is also
/// active).
#[cfg_attr(not(any(test, feature = "test-hooks", target_vendor = "apple")), allow(dead_code))]
#[doc(hidden)] pub fn instances_need_backdrop_copy(
    instances: &[crate::render::Instance],
    viewport: (u32, u32),
    has_compositor: bool,
) -> bool {
    for inst in instances {
        match inst.kind() {
            Some(crate::render::Kind::BackdropBlur) => {
                if crate::render::backdrop_blur_visible(inst, viewport) {
                    return true;
                }
            }
            Some(crate::render::Kind::Effect) if has_compositor && inst.params[0] != 0.0 => {
                return true;
            }
            _ => {}
        }
    }
    false
}

/// Whether the current frame needs `TextureUsages::COPY_SRC` on the presentation drawable.
///
/// Returns `false` when an offscreen straight-alpha composition pass (`AlphaSurface`) is active
/// because both UI draws and staged frame captures target that offscreen texture (which already
/// carries `COPY_SRC`).
#[cfg_attr(not(any(test, feature = "test-hooks", target_vendor = "apple")), allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn frame_needs_drawable_copy_src(
    instances: &[crate::render::Instance],
    viewport: (u32, u32),
    has_compositor: bool,
    has_pending_captures: bool,
    has_alpha_pass: bool,
) -> bool {
    if has_alpha_pass {
        return false;
    }
    has_pending_captures || instances_need_backdrop_copy(instances, viewport, has_compositor)
}

/// Explicit state machine tracking lazy `TextureUsages::COPY_SRC` reconfiguration on a Metal
/// presentation surface.
#[cfg_attr(not(any(test, feature = "test-hooks", target_vendor = "apple")), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum MetalCopySrc {
    /// Configured with `RENDER_ATTACHMENT` alone (`CAMetalLayer.framebufferOnly = YES`).
    #[default]
    FramebufferOnly,
    /// Configured with `RENDER_ATTACHMENT | COPY_SRC` (plus `TEXTURE_BINDING` when advertised,
    /// `framebufferOnly = NO`) and used by the active or most recently presented frame.
    Active,
    /// Configured with `RENDER_ATTACHMENT | COPY_SRC` (plus `TEXTURE_BINDING` when advertised);
    /// waiting for [`COPY_SRC_IDLE_FRAMES`] consecutive unused presented frames before scheduling
    /// a downgrade.
    Cooldown { idle_frames: u32 },
    /// Cooldown elapsed; downgrade to `RENDER_ATTACHMENT` before the next drawable acquisition
    /// unless the incoming frame needs `COPY_SRC` again.
    PendingDowngrade,
    /// The surface's capabilities did not advertise `COPY_SRC`; do not retry upgrading until the
    /// surface is replaced.
    Unsupported,
}

/// Events driving [`MetalCopySrc::step`].
#[cfg_attr(not(any(test, feature = "test-hooks", target_vendor = "apple")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum MetalCopySrcEvent {
    /// Checked immediately before acquiring the next drawable (zero wasted drawables).
    PreAcquire { needed: bool },
    /// Checked after `step_runtime` while a drawable is already held; only upgrades (never drops
    /// a drawable merely to downgrade).
    PostStep { needed: bool },
    /// Recorded once a frame has been presented with whether it required drawable `COPY_SRC`.
    FramePresented { used: bool },
    /// The surface's reported capabilities omit `COPY_SRC`.
    CopySrcUnsupported,
    /// `Surface::configure` failed while toggling `COPY_SRC`; restore state matching the reverted
    /// `config.usage`.
    ConfigureFailed { has_copy_src: bool },
    /// The surface was replaced with a fresh `RENDER_ATTACHMENT` configuration.
    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
    Reset,
}

/// Reconfiguration action emitted by [`MetalCopySrc::step`].
#[cfg_attr(not(any(test, feature = "test-hooks", target_vendor = "apple")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum MetalCopySrcEffect {
    /// Reconfigure the Metal surface to `RENDER_ATTACHMENT | COPY_SRC` (plus `TEXTURE_BINDING`
    /// when advertised by the surface capabilities, `framebufferOnly = NO`).
    EnableCopySrc,
    /// Reconfigure the Metal surface to `RENDER_ATTACHMENT` (`framebufferOnly = YES`).
    DisableCopySrc,
}

#[cfg_attr(not(any(test, feature = "test-hooks", target_vendor = "apple")), allow(dead_code))]
impl MetalCopySrc {
    /// Advances the state machine by one event and returns any surface reconfiguration effect.
    #[doc(hidden)] pub fn step(&mut self, event: MetalCopySrcEvent) -> Effects<MetalCopySrcEffect> {
        use MetalCopySrc as S;
        use MetalCopySrcEffect as F;
        use MetalCopySrcEvent as E;
        match (*self, event) {
            (S::FramebufferOnly, E::PreAcquire { needed: true } | E::PostStep { needed: true }) => {
                *self = S::Active;
                Effects::one(F::EnableCopySrc)
            }
            (S::PendingDowngrade, E::PreAcquire { needed: false }) => {
                *self = S::FramebufferOnly;
                Effects::one(F::DisableCopySrc)
            }
            (S::Cooldown { .. } | S::PendingDowngrade, E::PreAcquire { needed: true } | E::PostStep { needed: true }) => {
                *self = S::Active;
                Effects::none()
            }
            (S::Active | S::Cooldown { .. } | S::PendingDowngrade, E::FramePresented { used: true }) => {
                *self = S::Active;
                Effects::none()
            }
            (S::Active, E::FramePresented { used: false }) => {
                *self = if COPY_SRC_IDLE_FRAMES <= 1 {
                    S::PendingDowngrade
                } else {
                    S::Cooldown { idle_frames: 1 }
                };
                Effects::none()
            }
            (S::Cooldown { idle_frames }, E::FramePresented { used: false }) => {
                let next = idle_frames.saturating_add(1);
                *self = if next >= COPY_SRC_IDLE_FRAMES {
                    S::PendingDowngrade
                } else {
                    S::Cooldown { idle_frames: next }
                };
                Effects::none()
            }
            (_, E::CopySrcUnsupported) => {
                *self = S::Unsupported;
                Effects::none()
            }
            (_, E::ConfigureFailed { has_copy_src }) => {
                *self = if has_copy_src { S::Active } else { S::FramebufferOnly };
                Effects::none()
            }
            (_, E::Reset) => {
                *self = S::FramebufferOnly;
                Effects::none()
            }
            (
                S::FramebufferOnly | S::Active | S::Cooldown { .. } | S::Unsupported,
                E::PreAcquire { needed: false },
            )
            | (S::Active | S::Unsupported, E::PreAcquire { needed: true } | E::PostStep { needed: true })
            | (_, E::PostStep { needed: false })
            | (S::FramebufferOnly | S::Unsupported, E::FramePresented { .. })
            | (S::PendingDowngrade, E::FramePresented { used: false }) => Effects::none(),
        }
    }

    /// Whether a pre-acquire check can emit a transition (skips scanning instances while steady in
    /// `Active`, `Cooldown`, or `Unsupported`).
    #[inline]
    #[doc(hidden)] pub const fn needs_pre_acquire_check(self) -> bool {
        matches!(self, Self::FramebufferOnly | Self::PendingDowngrade)
    }

    /// Whether a post-step check can request a lazy upgrade reacquire.
    #[inline]
    #[doc(hidden)] pub const fn needs_post_step_check(self) -> bool {
        matches!(self, Self::FramebufferOnly)
    }

    /// Whether `note_presented` needs the frame's `COPY_SRC` usage flag to advance cooldown.
    #[inline]
    #[doc(hidden)] pub const fn tracks_presented(self) -> bool {
        matches!(self, Self::Active | Self::Cooldown { .. })
    }

    /// Whether this state currently configures `TextureUsages::COPY_SRC` on the Metal surface.
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub const fn has_copy_src(self) -> bool {
        matches!(self, Self::Active | Self::Cooldown { .. } | Self::PendingDowngrade)
    }

    /// The Metal [`wgpu::TextureUsages`] corresponding to this state (never includes `COPY_DST`).
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub const fn usage(self) -> rune_gpu::TextureUsages {
        if self.has_copy_src() {
            rune_gpu::TextureUsages::RENDER_ATTACHMENT.union(rune_gpu::TextureUsages::COPY_SRC)
        } else {
            rune_gpu::TextureUsages::RENDER_ATTACHMENT
        }
    }

    /// Records a presented frame's drawable `COPY_SRC` usage (produces no immediate effects).
    #[inline]
    #[doc(hidden)] pub fn note_presented(&mut self, used: bool) {
        let effects = self.step(MetalCopySrcEvent::FramePresented { used });
        debug_assert!(effects.is_empty());
    }

    /// Resets state to [`Self::FramebufferOnly`] after replacing the underlying surface.
    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn reset(&mut self) {
        let effects = self.step(MetalCopySrcEvent::Reset);
        debug_assert!(effects.is_empty());
    }
}

/// Applies `effect` to `config.usage` and invokes `apply(config)`, rolling both `config.usage`
/// and `state` back on failure and marking [`MetalCopySrc::Unsupported`] if `supported_usages`
/// omits `COPY_SRC`. When `TEXTURE_BINDING` is also advertised (native Metal, unlike `wgpu-hal`
/// Metal), `EnableCopySrc` includes it alongside `COPY_SRC` so backdrop splits can sample the
/// drawable through the cached `textureLoad` render pass instead of opening an
/// `MTLBlitCommandEncoder` while keeping `COPY_SRC` for readbacks, hazard checks, and
/// `copy_texture_to_texture` fallbacks. Returns `Ok(true)` when `apply` succeeded.
#[cfg(any(test, feature = "test-hooks", target_vendor = "apple"))]
#[doc(hidden)] pub fn apply_metal_copy_src_with(
    config: &mut rune_gpu::SurfaceConfiguration,
    state: &mut MetalCopySrc,
    effect: MetalCopySrcEffect,
    supported_usages: impl FnOnce() -> rune_gpu::TextureUsages,
    apply: impl FnOnce(&rune_gpu::SurfaceConfiguration) -> Result<(), String>,
) -> Result<bool, String> {
    let prev = config.usage;
    let next = match effect {
        MetalCopySrcEffect::EnableCopySrc => {
            let usages = supported_usages();
            if !usages.contains(rune_gpu::TextureUsages::COPY_SRC) {
                let none = state.step(MetalCopySrcEvent::CopySrcUnsupported);
                debug_assert!(none.is_empty());
                return Ok(false);
            }
            rune_gpu::TextureUsages::RENDER_ATTACHMENT
                | rune_gpu::TextureUsages::COPY_SRC
                | (usages & rune_gpu::TextureUsages::TEXTURE_BINDING)
        }
        MetalCopySrcEffect::DisableCopySrc => rune_gpu::TextureUsages::RENDER_ATTACHMENT,
    };
    if prev == next {
        return Ok(false);
    }
    config.usage = next;
    match apply(config) {
        Ok(()) => Ok(true),
        Err(err) => {
            config.usage = prev;
            let none = state.step(MetalCopySrcEvent::ConfigureFailed {
                has_copy_src: prev.contains(rune_gpu::TextureUsages::COPY_SRC),
            });
            debug_assert!(none.is_empty());
            Err(err)
        }
    }
}

/// Synchronizes a Metal surface's `COPY_SRC` usage immediately before drawable acquisition:
/// upgrades lazily when `needed()` is already known `true` (for example a queued `capture_frame`,
/// inspector snap, or quiet-timer backdrop blur), or downgrades back to `RENDER_ATTACHMENT`
/// (`framebufferOnly = YES`) once [`COPY_SRC_IDLE_FRAMES`] consecutive unused frames have elapsed.
///
/// Returns `Ok(true)` if the surface was reconfigured so the caller can invalidate damage and
/// record the configure. No-ops on non-Metal backends without calling `needed`.
#[cfg(target_vendor = "apple")]
#[doc(hidden)] pub fn sync_metal_copy_src_before_acquire(
    surface: &rune_gpu::Surface<'_>,
    gpu: &crate::render::Gpu,
    config: &mut rune_gpu::SurfaceConfiguration,
    state: &mut MetalCopySrc,
    needed: impl FnOnce() -> bool,
    meter: Option<&mut crate::frame::surface_stats::SurfaceMeter>,
) -> Result<bool, String> {
    if gpu.backend() != rune_gpu::Backend::Metal || !state.needs_pre_acquire_check() {
        return Ok(false);
    }
    let effects = state.step(MetalCopySrcEvent::PreAcquire { needed: needed() });
    let mut reconfigured = false;
    for effect in effects {
        reconfigured |= apply_metal_copy_src_with(
            config,
            state,
            effect,
            || surface.get_capabilities(&gpu.adapter).usages,
            |cfg| super::configure(surface, gpu, cfg),
        )?;
    }
    if reconfigured && let Some(meter) = meter {
        meter.configured();
    }
    Ok(reconfigured)
}

/// Lazily upgrades a Metal surface to `RENDER_ATTACHMENT | COPY_SRC` (plus `TEXTURE_BINDING` when
/// advertised) during post-step reacquire (after the old `framebufferOnly = YES` drawable has
/// already been dropped).
///
/// Returns `Ok(true)` if reconfigured, `Ok(false)` if already upgraded or if surface capabilities
/// lack `COPY_SRC` (marking `state` as [`MetalCopySrc::Unsupported`] so callers never loop), or
/// `Err` if `Surface::configure` failed (leaving `config.usage` and `state` rolled back).
#[cfg(target_vendor = "apple")]
#[doc(hidden)] pub fn upgrade_metal_copy_src(
    surface: &rune_gpu::Surface<'_>,
    gpu: &crate::render::Gpu,
    config: &mut rune_gpu::SurfaceConfiguration,
    state: &mut MetalCopySrc,
    meter: Option<&mut crate::frame::surface_stats::SurfaceMeter>,
) -> Result<bool, String> {
    if gpu.backend() != rune_gpu::Backend::Metal || !state.needs_post_step_check() {
        return Ok(false);
    }
    let effects = state.step(MetalCopySrcEvent::PostStep { needed: true });
    let mut reconfigured = false;
    for effect in effects {
        reconfigured |= apply_metal_copy_src_with(
            config,
            state,
            effect,
            || surface.get_capabilities(&gpu.adapter).usages,
            |cfg| super::configure(surface, gpu, cfg),
        )?;
    }
    if reconfigured && let Some(meter) = meter {
        meter.configured();
    }
    Ok(reconfigured)
}
