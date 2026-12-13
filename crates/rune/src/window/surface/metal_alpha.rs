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

use crate::machine::Effects;

/// Consecutive presented frames without an under-hosted native view before an opaque macOS window
/// restores `CompositeAlphaMode::Opaque` (`CAMetalLayer.opaque = YES`).
pub(crate) const ALPHA_IDLE_FRAMES: u32 = super::usage::COPY_SRC_IDLE_FRAMES;

/// Whether any recorded draw in `draws` is hosted beneath Rune's canvas.
#[inline]
pub(crate) fn draws_need_under_alpha(draws: &[crate::NativeViewDraw]) -> bool {
    draws
        .iter()
        .any(|d| d.placement == crate::NativeViewPlacement::Under)
}

/// Whether an opaque macOS window needs dynamic `CompositeAlphaMode::PostMultiplied` for `draws`.
///
/// Transparent windows already own `PostMultiplied` and never transition through [`MetalAlpha`].
#[inline]
pub(crate) fn frame_needs_under_alpha(
    window_transparent: bool,
    draws: &[crate::NativeViewDraw],
) -> bool {
    !window_transparent && draws_need_under_alpha(draws)
}

/// Explicit state machine tracking lazy `CompositeAlphaMode::PostMultiplied` reconfiguration on
/// opaque macOS Metal surfaces when [`El::native_view_under`](crate::El::native_view_under) is
/// active.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum MetalAlpha {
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
pub(crate) enum MetalAlphaEvent {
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
pub(crate) enum MetalAlphaEffect {
    /// Reconfigure the Metal surface to `CompositeAlphaMode::PostMultiplied`.
    EnablePostMultiplied,
    /// Restore the Metal surface to `CompositeAlphaMode::Opaque`.
    RestoreOpaque,
}

impl MetalAlpha {
    /// Advances the state machine by one event and returns any surface reconfiguration effect.
    pub(crate) fn step(&mut self, event: MetalAlphaEvent) -> Effects<MetalAlphaEffect> {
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
    pub(crate) const fn needs_pre_acquire_check(self) -> bool {
        matches!(self, Self::Opaque | Self::PendingOpaque)
    }

    /// Whether a post-step check can request a lazy upgrade reacquire.
    #[inline]
    pub(crate) const fn needs_post_step_check(self) -> bool {
        matches!(self, Self::Opaque)
    }

    /// Whether `note_presented` needs the frame's under-host flag to advance cooldown.
    #[inline]
    pub(crate) const fn tracks_presented(self) -> bool {
        matches!(self, Self::Active | Self::Cooldown { .. })
    }

    /// Records a presented frame's under-host usage (produces no immediate effects).
    #[inline]
    pub(crate) fn note_presented(&mut self, used: bool) {
        let effects = self.step(MetalAlphaEvent::FramePresented { used });
        debug_assert!(effects.is_empty());
    }

    /// Resets state to [`Self::Opaque`] after surface replacement or window transparency change.
    #[inline]
    pub(crate) fn reset(&mut self) {
        let effects = self.step(MetalAlphaEvent::Reset);
        debug_assert!(effects.is_empty());
    }
}

/// Applies `effect` to `config.alpha_mode` and invokes `apply(config)`, rolling both
/// `config.alpha_mode` and `state` back on failure and marking [`MetalAlpha::Unsupported`] if
/// `supported_alpha_modes` omits `PostMultiplied`.
pub(super) fn apply_metal_alpha_with(
    config: &mut wgpu::SurfaceConfiguration,
    state: &mut MetalAlpha,
    effect: MetalAlphaEffect,
    supported_alpha_modes: impl FnOnce() -> Vec<wgpu::CompositeAlphaMode>,
    apply: impl FnOnce(&wgpu::SurfaceConfiguration) -> Result<(), String>,
) -> Result<bool, String> {
    let prev = config.alpha_mode;
    let next = match effect {
        MetalAlphaEffect::EnablePostMultiplied => {
            if !supported_alpha_modes().contains(&wgpu::CompositeAlphaMode::PostMultiplied) {
                let none = state.step(MetalAlphaEvent::PostMultipliedUnsupported);
                debug_assert!(none.is_empty());
                return Ok(false);
            }
            wgpu::CompositeAlphaMode::PostMultiplied
        }
        MetalAlphaEffect::RestoreOpaque => wgpu::CompositeAlphaMode::Opaque,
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
                is_post_multiplied: prev == wgpu::CompositeAlphaMode::PostMultiplied,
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
pub(crate) fn sync_metal_alpha_before_acquire(
    surface: &wgpu::Surface<'_>,
    gpu: &crate::render::Gpu,
    config: &mut wgpu::SurfaceConfiguration,
    state: &mut MetalAlpha,
    needed: impl FnOnce() -> bool,
    meter: Option<&mut crate::frame::surface_stats::SurfaceMeter>,
) -> Result<bool, String> {
    if gpu.backend() != wgpu::Backend::Metal || !state.needs_pre_acquire_check() {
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
pub(crate) fn upgrade_metal_alpha(
    surface: &wgpu::Surface<'_>,
    gpu: &crate::render::Gpu,
    config: &mut wgpu::SurfaceConfiguration,
    state: &mut MetalAlpha,
    meter: Option<&mut crate::frame::surface_stats::SurfaceMeter>,
) -> Result<bool, String> {
    if gpu.backend() != wgpu::Backend::Metal || !state.needs_post_step_check() {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NativeView, NativeViewDraw, NativeViewPlacement};

    fn test_config() -> wgpu::SurfaceConfiguration {
        wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: wgpu::TextureFormat::Bgra8UnormSrgb,
            width: 800,
            height: 600,
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode: wgpu::CompositeAlphaMode::Opaque,
            view_formats: vec![],
            color_space: wgpu::SurfaceColorSpace::Auto,
        }
    }

    fn draw_with(placement: NativeViewPlacement) -> NativeViewDraw {
        let nv = NativeView::new();
        NativeViewDraw {
            id: rune_motion::NodeId(1),
            view_id: nv.id(),
            rect: [0.0, 0.0, 100.0, 80.0],
            clip: None,
            radius: 0.0,
            continuous: false,
            opacity: 1.0,
            placement,
            inert: false,
            ignores_invert_colors: true,
            occluders: Vec::new(),
            weak: nv.downgrade(),
            punch_at: None,
        }
    }

    #[test]
    fn frame_needs_under_alpha_respects_window_transparency_and_placement() {
        let above = [draw_with(NativeViewPlacement::Above)];
        let under = [draw_with(NativeViewPlacement::Under)];
        assert!(!frame_needs_under_alpha(false, &[]));
        assert!(!frame_needs_under_alpha(false, &above));
        assert!(frame_needs_under_alpha(false, &under));
        assert!(!frame_needs_under_alpha(true, &under));
    }

    #[test]
    fn upgrades_on_post_step_and_restores_opaque_after_cooldown() {
        let mut state = MetalAlpha::default();
        assert_eq!(state, MetalAlpha::Opaque);
        assert!(state.needs_post_step_check());

        assert_eq!(
            state.step(MetalAlphaEvent::PostStep { needed: true }),
            Effects::one(MetalAlphaEffect::EnablePostMultiplied)
        );
        assert_eq!(state, MetalAlpha::Active);
        assert!(!state.needs_post_step_check());
        assert!(state.tracks_presented());

        state.note_presented(true);
        assert_eq!(state, MetalAlpha::Active);

        for frame in 1..ALPHA_IDLE_FRAMES {
            state.note_presented(false);
            assert_eq!(state, MetalAlpha::Cooldown { idle_frames: frame });
            assert!(!state.needs_pre_acquire_check());
        }
        state.note_presented(false);
        assert_eq!(state, MetalAlpha::PendingOpaque);
        assert!(state.needs_pre_acquire_check());

        assert_eq!(
            state.step(MetalAlphaEvent::PreAcquire { needed: false }),
            Effects::one(MetalAlphaEffect::RestoreOpaque)
        );
        assert_eq!(state, MetalAlpha::Opaque);
    }

    #[test]
    fn re_demand_during_cooldown_or_pending_cancels_restore() {
        let mut state = MetalAlpha::Active;
        for _ in 1..ALPHA_IDLE_FRAMES {
            state.note_presented(false);
        }
        assert_eq!(state, MetalAlpha::Cooldown { idle_frames: ALPHA_IDLE_FRAMES - 1 });
        state.note_presented(true);
        assert_eq!(state, MetalAlpha::Active);

        for _ in 0..ALPHA_IDLE_FRAMES {
            state.note_presented(false);
        }
        assert_eq!(state, MetalAlpha::PendingOpaque);
        assert_eq!(state.step(MetalAlphaEvent::PreAcquire { needed: true }), Effects::none());
        assert_eq!(state, MetalAlpha::Active);
    }

    #[test]
    fn apply_handles_unsupported_and_configure_rollback() {
        let mut cfg = test_config();
        let mut state = MetalAlpha::Opaque;
        let Effects::One(up) = state.step(MetalAlphaEvent::PostStep { needed: true }) else {
            panic!("expected EnablePostMultiplied");
        };
        let res = apply_metal_alpha_with(
            &mut cfg,
            &mut state,
            up,
            || vec![wgpu::CompositeAlphaMode::Opaque],
            |_| Ok(()),
        );
        assert_eq!(res, Ok(false));
        assert_eq!(state, MetalAlpha::Unsupported);
        assert_eq!(cfg.alpha_mode, wgpu::CompositeAlphaMode::Opaque);

        state.reset();
        assert_eq!(state, MetalAlpha::Opaque);
        let Effects::One(up) = state.step(MetalAlphaEvent::PreAcquire { needed: true }) else {
            panic!("expected EnablePostMultiplied");
        };
        let err = apply_metal_alpha_with(
            &mut cfg,
            &mut state,
            up,
            || {
                vec![
                    wgpu::CompositeAlphaMode::Opaque,
                    wgpu::CompositeAlphaMode::PostMultiplied,
                ]
            },
            |next| {
                assert_eq!(next.alpha_mode, wgpu::CompositeAlphaMode::PostMultiplied);
                Err("refused".to_owned())
            },
        );
        assert_eq!(err, Err("refused".to_owned()));
        assert_eq!(cfg.alpha_mode, wgpu::CompositeAlphaMode::Opaque);
        assert_eq!(state, MetalAlpha::Opaque);

        let Effects::One(up) = state.step(MetalAlphaEvent::PreAcquire { needed: true }) else {
            panic!("expected EnablePostMultiplied");
        };
        assert_eq!(
            apply_metal_alpha_with(
                &mut cfg,
                &mut state,
                up,
                || {
                    vec![
                        wgpu::CompositeAlphaMode::Opaque,
                        wgpu::CompositeAlphaMode::PostMultiplied,
                    ]
                },
                |_| Ok(()),
            ),
            Ok(true)
        );
        assert_eq!(cfg.alpha_mode, wgpu::CompositeAlphaMode::PostMultiplied);
        assert_eq!(state, MetalAlpha::Active);
    }
}