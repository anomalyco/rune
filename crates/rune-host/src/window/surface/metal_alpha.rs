//! Dynamic `CAMetalLayer` non-opaque alpha switching on opaque macOS windows for
//! [`El::native_view_under`](crate::El::native_view_under).
//!
//! Opaque macOS windows default to `CompositeAlphaMode::Opaque` (`CAMetalLayer.opaque = YES`),
//! enabling compact 10-bit wide color (`BGR10_XR*`) and avoiding compositor alpha blending across
//! the window. While at least one [`NativeViewDraw`](crate::NativeViewDraw) uses
//! [`NativeViewPlacement::Under`](crate::NativeViewPlacement::Under), this state machine switches
//! `SurfaceConfiguration.alpha_mode` to `CompositeAlphaMode::PostMultiplied`
//! (`CAMetalLayer.opaque = NO`, automatically falling back from 0-alpha `BGR10_XR*`) without
//! altering `NSWindow.isOpaque`, `WindowOptions.transparent`, or `RuntimeCore.transparent`.
//!
//! Mirrors [`super::MetalCopySrc`]: upgrades before the first under-host frame presents via
//! `PostStepCheck::Reacquire`, and waits [`ALPHA_IDLE_FRAMES`] consecutive presented frames after
//! the last under-host unmounts before restoring `CompositeAlphaMode::Opaque` ahead of the next
//! drawable acquisition.

use rune_runtime::native_view::{NativeViewDraw, NativeViewPlacement};

use crate::machine::Effects;

/// Consecutive presented frames without an under-hosted native view before an opaque macOS window
/// restores `CompositeAlphaMode::Opaque` (`CAMetalLayer.opaque = YES`).
#[doc(hidden)] pub const ALPHA_IDLE_FRAMES: u32 = super::usage::COPY_SRC_IDLE_FRAMES;

/// Whether any recorded draw in `draws` is hosted beneath Rune's canvas.
#[inline]
#[doc(hidden)] pub fn draws_need_under_alpha(draws: &[NativeViewDraw]) -> bool {
    draws
        .iter()
        .any(|d| d.placement == NativeViewPlacement::Under)
}

/// Whether an opaque macOS window needs dynamic `CompositeAlphaMode::PostMultiplied` for `draws`.
///
/// Transparent windows already own `PostMultiplied` and never transition through [`MetalAlpha`].
#[inline]
#[doc(hidden)] pub fn frame_needs_under_alpha(
    window_transparent: bool,
    draws: &[NativeViewDraw],
) -> bool {
    !window_transparent && draws_need_under_alpha(draws)
}

/// Explicit state machine tracking lazy `CompositeAlphaMode::PostMultiplied` reconfiguration on
/// opaque macOS Metal surfaces when [`El::native_view_under`](crate::El::native_view_under) is
/// active.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum MetalAlpha {
    /// Configured with `CompositeAlphaMode::Opaque` (`CAMetalLayer.opaque = YES`).
    #[default]
    Opaque,
    /// Configured with `CompositeAlphaMode::PostMultiplied` (`CAMetalLayer.opaque = NO`) while an
    /// under-host is active or was presented on the latest frame.
    Active,
    /// Configured with `CompositeAlphaMode::PostMultiplied`, waiting [`ALPHA_IDLE_FRAMES`]
    /// consecutive presented frames without an under-host before scheduling restoration to
    /// `Opaque`.
    Cooldown { idle_frames: u32 },
    /// Cooldown elapsed; restore `CompositeAlphaMode::Opaque` before the next drawable
    /// acquisition unless an under-host is active again.
    PendingOpaque,
    /// Surface capabilities did not advertise `PostMultiplied`; do not retry until surface reset.
    Unsupported,
}

/// Events driving [`MetalAlpha::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum MetalAlphaEvent {
    /// Checked immediately before acquiring the next drawable (zero wasted drawables).
    PreAcquire { needed: bool },
    /// Checked after `step_runtime` while a drawable is already held; only upgrades.
    PostStep { needed: bool },
    /// Recorded once a frame has presented with whether it needed under-host alpha.
    FramePresented { used: bool },
    /// Surface capabilities omit `CompositeAlphaMode::PostMultiplied`.
    PostMultipliedUnsupported,
    /// `Surface::configure` failed while toggling `alpha_mode`; restore state matching the
    /// reverted `config.alpha_mode`.
    ConfigureFailed { is_post_multiplied: bool },
    /// Surface was replaced or window transparency changed.
    Reset,
}

/// Reconfiguration action emitted by [`MetalAlpha::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum MetalAlphaEffect {
    /// Reconfigure the Metal surface to `CompositeAlphaMode::PostMultiplied`.
    EnablePostMultiplied,
    /// Restore the Metal surface to `CompositeAlphaMode::Opaque`.
    RestoreOpaque,
}

impl MetalAlpha {
    /// Advances the state machine by one event and returns any surface reconfiguration effect.
    #[doc(hidden)] pub fn step(&mut self, event: MetalAlphaEvent) -> Effects<MetalAlphaEffect> {
        use MetalAlpha as S;
        use MetalAlphaEffect as F;
        use MetalAlphaEvent as E;
        match (*self, event) {
            (S::Opaque, E::PreAcquire { needed: true } | E::PostStep { needed: true }) => {
                *self = S::Active;
                Effects::one(F::EnablePostMultiplied)
            }
            (S::PendingOpaque, E::PreAcquire { needed: false }) => {
                *self = S::Opaque;
                Effects::one(F::RestoreOpaque)
            }
            (
                S::Cooldown { .. } | S::PendingOpaque,
                E::PreAcquire { needed: true } | E::PostStep { needed: true },
            ) => {
                *self = S::Active;
                Effects::none()
            }
            (
                S::Active | S::Cooldown { .. } | S::PendingOpaque,
                E::FramePresented { used: true },
            ) => {
                *self = S::Active;
                Effects::none()
            }
            (S::Active, E::FramePresented { used: false }) => {
                *self = if ALPHA_IDLE_FRAMES <= 1 {
                    S::PendingOpaque
                } else {
                    S::Cooldown { idle_frames: 1 }
                };
                Effects::none()
            }
            (S::Cooldown { idle_frames }, E::FramePresented { used: false }) => {
                let next = idle_frames.saturating_add(1);
                *self = if next >= ALPHA_IDLE_FRAMES {
                    S::PendingOpaque
                } else {
                    S::Cooldown { idle_frames: next }
                };
                Effects::none()
            }
            (_, E::PostMultipliedUnsupported) => {
                *self = S::Unsupported;
                Effects::none()
            }
            (_, E::ConfigureFailed { is_post_multiplied }) => {
                *self = if is_post_multiplied { S::Active } else { S::Opaque };
                Effects::none()
            }
            (_, E::Reset) => {
                *self = S::Opaque;
                Effects::none()
            }
            (
                S::Opaque | S::Active | S::Cooldown { .. } | S::Unsupported,
                E::PreAcquire { needed: false },
            )
            | (
                S::Active | S::Unsupported,
                E::PreAcquire { needed: true } | E::PostStep { needed: true },
            )
            | (_, E::PostStep { needed: false })
            | (S::Opaque | S::Unsupported, E::FramePresented { .. })
            | (S::PendingOpaque, E::FramePresented { used: false }) => Effects::none(),
        }
    }

    /// Whether a pre-acquire check can emit a transition.
    #[inline]
    #[doc(hidden)] pub const fn needs_pre_acquire_check(self) -> bool {
        matches!(self, Self::Opaque | Self::PendingOpaque)
    }

    /// Whether a post-step check can request a lazy upgrade reacquire.
    #[inline]
    #[doc(hidden)] pub const fn needs_post_step_check(self) -> bool {
        matches!(self, Self::Opaque)
    }

    /// Whether `note_presented` needs the frame's under-host flag to advance cooldown.
    #[inline]
    #[doc(hidden)] pub const fn tracks_presented(self) -> bool {
        matches!(self, Self::Active | Self::Cooldown { .. })
    }

    /// Records a presented frame's under-host usage (produces no immediate effects).
    #[inline]
    #[doc(hidden)] pub fn note_presented(&mut self, used: bool) {
        let effects = self.step(MetalAlphaEvent::FramePresented { used });
        debug_assert!(effects.is_empty());
    }

    /// Resets state to [`Self::Opaque`] after surface replacement or window transparency change.
    #[inline]
    #[doc(hidden)] pub fn reset(&mut self) {
        let effects = self.step(MetalAlphaEvent::Reset);
        debug_assert!(effects.is_empty());
    }
}

/// Applies `effect` to `config.alpha_mode` and invokes `apply(config)`, rolling both
/// `config.alpha_mode` and `state` back on failure and marking [`MetalAlpha::Unsupported`] if
/// `supported_alpha_modes` omits `PostMultiplied`.
#[doc(hidden)] pub fn apply_metal_alpha_with(
    config: &mut rune_gpu::SurfaceConfiguration,
    state: &mut MetalAlpha,
    effect: MetalAlphaEffect,
    supported_alpha_modes: impl FnOnce() -> Vec<rune_gpu::CompositeAlphaMode>,
    apply: impl FnOnce(&rune_gpu::SurfaceConfiguration) -> Result<(), String>,
) -> Result<bool, String> {
    let prev = config.alpha_mode;
    let next = match effect {
        MetalAlphaEffect::EnablePostMultiplied => {
            if !supported_alpha_modes().contains(&rune_gpu::CompositeAlphaMode::PostMultiplied) {
                let none = state.step(MetalAlphaEvent::PostMultipliedUnsupported);
                debug_assert!(none.is_empty());
                return Ok(false);
            }
            rune_gpu::CompositeAlphaMode::PostMultiplied
        }
        MetalAlphaEffect::RestoreOpaque => rune_gpu::CompositeAlphaMode::Opaque,
    };
    if prev == next {
        return Ok(false);
    }
    config.alpha_mode = next;
    match apply(config) {
        Ok(()) => Ok(true),
        Err(err) => {
            config.alpha_mode = prev;
            let none = state.step(MetalAlphaEvent::ConfigureFailed {
                is_post_multiplied: prev == rune_gpu::CompositeAlphaMode::PostMultiplied,
            });
            debug_assert!(none.is_empty());
            Err(err)
        }
    }
}

/// Synchronizes an opaque macOS Metal surface's `alpha_mode` immediately before drawable
/// acquisition (upgrades if already known needed, or restores `Opaque` once [`ALPHA_IDLE_FRAMES`]
/// consecutive frames without an under-host have elapsed).
#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn sync_metal_alpha_before_acquire(
    surface: &rune_gpu::Surface<'_>,
    gpu: &crate::render::Gpu,
    config: &mut rune_gpu::SurfaceConfiguration,
    state: &mut MetalAlpha,
    needed: impl FnOnce() -> bool,
    meter: Option<&mut crate::frame::surface_stats::SurfaceMeter>,
) -> Result<bool, String> {
    if gpu.backend() != rune_gpu::Backend::Metal || !state.needs_pre_acquire_check() {
        return Ok(false);
    }
    let effects = state.step(MetalAlphaEvent::PreAcquire { needed: needed() });
    let mut reconfigured = false;
    for effect in effects {
        reconfigured |= apply_metal_alpha_with(
            config,
            state,
            effect,
            || surface.get_capabilities(&gpu.adapter).alpha_modes,
            |cfg| super::configure(surface, gpu, cfg),
        )?;
    }
    if reconfigured && let Some(meter) = meter {
        meter.configured();
    }
    Ok(reconfigured)
}

/// Lazily upgrades an opaque macOS Metal surface to `CompositeAlphaMode::PostMultiplied` during
/// post-step reacquire before the first under-host frame presents.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn upgrade_metal_alpha(
    surface: &rune_gpu::Surface<'_>,
    gpu: &crate::render::Gpu,
    config: &mut rune_gpu::SurfaceConfiguration,
    state: &mut MetalAlpha,
    meter: Option<&mut crate::frame::surface_stats::SurfaceMeter>,
) -> Result<bool, String> {
    if gpu.backend() != rune_gpu::Backend::Metal || !state.needs_post_step_check() {
        return Ok(false);
    }
    let effects = state.step(MetalAlphaEvent::PostStep { needed: true });
    let mut reconfigured = false;
    for effect in effects {
        reconfigured |= apply_metal_alpha_with(
            config,
            state,
            effect,
            || surface.get_capabilities(&gpu.adapter).alpha_modes,
            |cfg| super::configure(surface, gpu, cfg),
        )?;
    }
    if reconfigured && let Some(meter) = meter {
        meter.configured();
    }
    Ok(reconfigured)
}
