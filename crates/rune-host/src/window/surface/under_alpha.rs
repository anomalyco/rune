//! Dynamic translucent alpha and `wl_surface` opaque-region switching on opaque Wayland
//! `xdg_toplevel` windows for [`El::native_view_under`](crate::El::native_view_under).
//!
//! Opaque Wayland windows keep `WindowOptions.transparent` and `RuntimeCore.transparent` `false` so
//! Rune's background stays opaque outside punched holes. While at least one [`NativeViewDraw`] uses
//! [`NativeViewPlacement::Under`], this state machine promotes an `Opaque` swap chain to the
//! surface's translucent alpha mode (preferring `PreMultiplied`) and clears the `wl_surface` opaque
//! region (deferring the clear until after the first alpha-format present on `Opaque -> alpha`
//! transitions for wlroots, #12140). Once the last under-hosted view is hidden, detached, removed,
//! or switched to `Above`, it restores the opaque region and (when no client-side frame needs
//! `PreMultiplied` corners) returns the swap chain to `CompositeAlphaMode::Opaque`.

use rune_gpu::CompositeAlphaMode;
use rune_runtime::native_view::{NativeViewDraw, NativeViewPlacement};

use crate::machine::Effects;

/// Whether any recorded draw in `draws` is hosted beneath Rune's canvas.
#[inline]
#[doc(hidden)] pub fn draws_need_under_alpha(draws: &[NativeViewDraw]) -> bool {
    draws.iter().any(|d| d.placement == NativeViewPlacement::Under)
}

/// Whether a desktop Unix window should suppress `BlendMode::DstOut` hole punches on the upcoming
/// paint pass (so an `Opaque` swap chain never shows a black hole before upgrading to alpha).
#[inline]
#[doc(hidden)] pub const fn should_suppress_under_punch(
    wayland: bool,
    alpha_mode: CompositeAlphaMode,
    state: WaylandUnderAlpha,
) -> bool {
    !wayland
        || matches!(alpha_mode, CompositeAlphaMode::Opaque)
        || matches!(state, WaylandUnderAlpha::Unsupported)
}

/// Explicit state machine tracking dynamic translucent alpha and cleared opaque region on opaque
/// Wayland `xdg_toplevel` windows while `El::native_view_under` is active.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum WaylandUnderAlpha {
    /// Normal opaque-region state (swap chain is `Opaque`, or `PreMultiplied` for CSD corners).
    #[default]
    Opaque,
    /// Opaque region is cleared (or deferred for the first alpha present) for an active under-host.
    Active,
    /// Surface refused or lacks a translucent alpha mode; do not retry until surface reset.
    Unsupported,
}

/// Events driving [`WaylandUnderAlpha::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WaylandUnderAlphaEvent {
    /// Observed after stepping the runtime on an opaque Wayland `xdg_toplevel`.
    Observe {
        needed: bool,
        alpha_is_opaque: bool,
        client_frame: bool,
    },
    /// Surface capabilities omit any translucent alpha mode, or enabling alpha failed.
    Unsupported,
    /// Surface was replaced or explicit window transparency changed.
    Reset,
}

/// Reconfiguration action emitted by [`WaylandUnderAlpha::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WaylandUnderAlphaEffect {
    /// Clear the `wl_surface` opaque region, first reconfiguring the swap chain when requested.
    Enable { reconfigure_alpha: bool },
    /// Restore the `wl_surface` opaque region, also returning the swap chain to `Opaque` when
    /// requested.
    Restore { reconfigure_alpha: bool },
}

impl WaylandUnderAlpha {
    /// Advances the state machine by one event and returns any surface/region effect.
    #[doc(hidden)] pub fn step(
        &mut self,
        event: WaylandUnderAlphaEvent,
    ) -> Effects<WaylandUnderAlphaEffect> {
        use WaylandUnderAlpha as S;
        use WaylandUnderAlphaEffect as F;
        use WaylandUnderAlphaEvent as E;
        match (*self, event) {
            (S::Opaque, E::Observe { needed: true, alpha_is_opaque, .. }) => {
                *self = S::Active;
                Effects::one(F::Enable { reconfigure_alpha: alpha_is_opaque })
            }
            (S::Active, E::Observe { needed: true, alpha_is_opaque: true, .. }) => {
                Effects::one(F::Enable { reconfigure_alpha: true })
            }
            (S::Active, E::Observe { needed: false, alpha_is_opaque, client_frame }) => {
                *self = S::Opaque;
                Effects::one(F::Restore {
                    reconfigure_alpha: !alpha_is_opaque && !client_frame,
                })
            }
            (_, E::Unsupported) => {
                *self = S::Unsupported;
                Effects::none()
            }
            (_, E::Reset) => {
                *self = S::Opaque;
                Effects::none()
            }
            _ => Effects::none(),
        }
    }

    /// Returns the effect [`Self::step`] would emit for `Observe` without mutating `self`.
    #[inline]
    #[doc(hidden)] pub fn preview(
        self,
        needed: bool,
        alpha_is_opaque: bool,
        client_frame: bool,
    ) -> Option<WaylandUnderAlphaEffect> {
        let mut copy = self;
        copy.step(WaylandUnderAlphaEvent::Observe { needed, alpha_is_opaque, client_frame })
            .into_iter()
            .next()
    }

    #[inline]
    #[doc(hidden)] pub const fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }

    #[inline]
    #[doc(hidden)] pub const fn is_unsupported(self) -> bool {
        matches!(self, Self::Unsupported)
    }

    #[inline]
    #[doc(hidden)] pub fn reset(&mut self) {
        let _ = self.step(WaylandUnderAlphaEvent::Reset);
    }
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
impl crate::window::host::Host {
    /// Resets dynamic Wayland under-alpha bookkeeping after a swap-chain replacement, restoring the
    /// opaque region when the window itself is opaque.
    #[doc(hidden)] pub fn reset_wayland_under_alpha_on(
        w: &mut crate::window::surface::Win,
        window_transparent: bool,
    ) {
        let was_active = w.native.wayland_under_alpha.is_active();
        w.native.wayland_under_alpha.reset();
        w.native.wayland_pending_transparent = false;
        if was_active && !window_transparent && !w.is_panel() {
            w.window.set_transparent(false);
        }
    }

    /// Post-step check for Wayland `El::native_view_under` on an opaque `xdg_toplevel`.
    ///
    /// Applies opaque-region-only changes immediately (when a client-side frame already holds a
    /// `PreMultiplied` swap chain) and returns `true` only when the swap chain's `alpha_mode` must
    /// be reconfigured via `ReacquireReason::SurfaceUsage`.
    #[doc(hidden)] pub fn wayland_under_alpha_post_step(&mut self) -> bool {
        if !self.wayland {
            return false;
        }
        if self.options.transparent {
            if let Some(w) = self.win.as_mut() {
                w.native.wayland_under_alpha.reset();
            }
            return false;
        }
        let Some(client_frame) = self.win.as_ref().map(|w| self.client_frame(&w.window)) else {
            return false;
        };
        let needed = draws_need_under_alpha(self.app.rt().native_views());
        let Some(w) = self.win.as_mut() else {
            return false;
        };
        if w.is_panel() || w.surface.is_none() {
            return false;
        }
        let alpha_is_opaque = w.config.alpha_mode == CompositeAlphaMode::Opaque;
        match w.native.wayland_under_alpha.preview(needed, alpha_is_opaque, client_frame) {
            Some(WaylandUnderAlphaEffect::Enable { reconfigure_alpha: false }) => {
                let _ = w.native.wayland_under_alpha.step(WaylandUnderAlphaEvent::Observe {
                    needed,
                    alpha_is_opaque,
                    client_frame,
                });
                w.native.wayland_pending_transparent = false;
                w.window.set_transparent(true);
                w.damage.reset();
                w.presented = None;
                false
            }
            Some(WaylandUnderAlphaEffect::Restore { reconfigure_alpha: false }) => {
                let _ = w.native.wayland_under_alpha.step(WaylandUnderAlphaEvent::Observe {
                    needed,
                    alpha_is_opaque,
                    client_frame,
                });
                w.native.wayland_pending_transparent = false;
                w.window.set_transparent(false);
                w.damage.reset();
                w.presented = None;
                false
            }
            Some(
                WaylandUnderAlphaEffect::Enable { reconfigure_alpha: true }
                | WaylandUnderAlphaEffect::Restore { reconfigure_alpha: true },
            ) => true,
            None => false,
        }
    }

    /// Reconfigures an opaque Wayland `xdg_toplevel` swap chain for `El::native_view_under` after
    /// dropping the current drawable. Returns `(ok, needs_reframe)`.
    #[doc(hidden)] pub fn apply_wayland_under_alpha_reacquire(&mut self) -> (bool, bool) {
        use crate::window::host::lifecycle::transparency::should_defer_wayland_transparent;
        use crate::window::surface::{alpha_pass, configure_checked, effective_srgb_blend_for_config};

        if !self.wayland || self.options.transparent {
            return (true, false);
        }
        let Some(client_frame) = self.win.as_ref().map(|w| self.client_frame(&w.window)) else {
            return (true, false);
        };
        let srgb_blend = self.app.rt().srgb_blend();
        let needed = draws_need_under_alpha(self.app.rt().native_views());
        let key = self.native_handle.key().to_owned();
        let (Some((gpu, _)), Some(w)) = (self.gpu.as_ref(), self.win.as_mut()) else {
            return (true, false);
        };
        let Some(surface) = w.surface.as_ref() else {
            return (true, false);
        };
        if w.is_panel() || w.config.width == 0 || w.config.height == 0 {
            return (true, false);
        }
        let alpha_is_opaque = w.config.alpha_mode == CompositeAlphaMode::Opaque;
        let effect = w
            .native
            .wayland_under_alpha
            .step(WaylandUnderAlphaEvent::Observe { needed, alpha_is_opaque, client_frame })
            .into_iter()
            .next();
        match effect {
            Some(WaylandUnderAlphaEffect::Enable { reconfigure_alpha: true }) => {
                let Some(next_alpha) = crate::render::translucency::mode(surface, &gpu.adapter)
                else {
                    let _ = w.native.wayland_under_alpha.step(WaylandUnderAlphaEvent::Unsupported);
                    let rt = self.app.rt_mut();
                    rt.paint.set_suppress_under_punch(true);
                    rt.set_native_view_under_supported(false);
                    return (true, true);
                };
                let prev_alpha = w.config.alpha_mode;
                let mut next_config = w.config.clone();
                next_config.alpha_mode = next_alpha;
                if let Err(err) = configure_checked(surface, gpu, &next_config) {
                    eprintln!(
                        "rune: could not enable alpha for native_view_under on {key}: {}",
                        err.message
                    );
                    rune_core::diagnostic::emit(
                        rune_core::diagnostic::DiagnosticSubsystem::Surface,
                        rune_core::diagnostic::DiagnosticSeverity::Degraded,
                        rune_core::diagnostic::DiagnosticCode::SurfaceTransparencyUnavailable,
                        Some(key.as_str()),
                        format!("could not enable alpha for native_view_under: {}", err.message),
                    );
                    let _ = w.native.wayland_under_alpha.step(WaylandUnderAlphaEvent::Unsupported);
                    let rt = self.app.rt_mut();
                    rt.paint.set_suppress_under_punch(true);
                    rt.set_native_view_under_supported(false);
                    return (true, true);
                }
                w.config.alpha_mode = next_alpha;
                w.bump_swap_generation();
                let defer = should_defer_wayland_transparent(
                    true,
                    false,
                    true,
                    w.is_panel(),
                    prev_alpha,
                    next_alpha,
                    (w.config.width, w.config.height),
                );
                if defer {
                    w.native.wayland_pending_transparent = true;
                } else {
                    w.native.wayland_pending_transparent = false;
                    w.window.set_transparent(true);
                }
                let effective_srgb = effective_srgb_blend_for_config(&w.config, srgb_blend);
                let target_format = w.composition_target_format(effective_srgb);
                w.alpha = alpha_pass(gpu, true, &w.config, target_format);
                w.damage.reset();
                w.presented = None;
                self.app.rt_mut().paint.set_suppress_under_punch(false);
                (true, true)
            }
            Some(WaylandUnderAlphaEffect::Restore { reconfigure_alpha: true }) => {
                let mut next_config = w.config.clone();
                next_config.alpha_mode = CompositeAlphaMode::Opaque;
                if let Err(err) = configure_checked(surface, gpu, &next_config) {
                    eprintln!(
                        "rune: could not restore opaque alpha after native_view_under on {key}: {}",
                        err.message
                    );
                } else {
                    w.config.alpha_mode = CompositeAlphaMode::Opaque;
                    w.bump_swap_generation();
                    w.alpha = None;
                }
                w.native.wayland_pending_transparent = false;
                w.window.set_transparent(false);
                w.damage.reset();
                w.presented = None;
                let suppress = should_suppress_under_punch(
                    true,
                    w.config.alpha_mode,
                    w.native.wayland_under_alpha,
                );
                self.app.rt_mut().paint.set_suppress_under_punch(suppress);
                (true, false)
            }
            Some(WaylandUnderAlphaEffect::Enable { reconfigure_alpha: false }) => {
                w.native.wayland_pending_transparent = false;
                w.window.set_transparent(true);
                w.damage.reset();
                w.presented = None;
                self.app.rt_mut().paint.set_suppress_under_punch(false);
                (true, false)
            }
            Some(WaylandUnderAlphaEffect::Restore { reconfigure_alpha: false }) => {
                w.native.wayland_pending_transparent = false;
                w.window.set_transparent(false);
                w.damage.reset();
                w.presented = None;
                (true, false)
            }
            None => (true, false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        WaylandUnderAlpha, WaylandUnderAlphaEffect, WaylandUnderAlphaEvent,
        should_suppress_under_punch,
    };
    use rune_gpu::CompositeAlphaMode as Alpha;

    #[test]
    fn ssd_opaque_window_reconfigures_on_enable_and_restore() {
        let mut st = WaylandUnderAlpha::default();
        assert_eq!(st, WaylandUnderAlpha::Opaque);
        assert_eq!(
            st.preview(true, true, false),
            Some(WaylandUnderAlphaEffect::Enable { reconfigure_alpha: true })
        );
        assert_eq!(st, WaylandUnderAlpha::Opaque);
        let eff: Vec<_> = st
            .step(WaylandUnderAlphaEvent::Observe {
                needed: true,
                alpha_is_opaque: true,
                client_frame: false,
            })
            .into_iter()
            .collect();
        assert_eq!(eff, [WaylandUnderAlphaEffect::Enable { reconfigure_alpha: true }]);
        assert!(st.is_active());

        // Steady active frame with translucent swap chain is a no-op.
        assert_eq!(st.preview(true, false, false), None);

        // Removing the last under-host restores both opaque region and Opaque alpha mode.
        let eff: Vec<_> = st
            .step(WaylandUnderAlphaEvent::Observe {
                needed: false,
                alpha_is_opaque: false,
                client_frame: false,
            })
            .into_iter()
            .collect();
        assert_eq!(eff, [WaylandUnderAlphaEffect::Restore { reconfigure_alpha: true }]);
        assert_eq!(st, WaylandUnderAlpha::Opaque);
    }

    #[test]
    fn csd_premultiplied_window_toggles_only_opaque_region() {
        let mut st = WaylandUnderAlpha::Opaque;
        let eff: Vec<_> = st
            .step(WaylandUnderAlphaEvent::Observe {
                needed: true,
                alpha_is_opaque: false,
                client_frame: true,
            })
            .into_iter()
            .collect();
        assert_eq!(eff, [WaylandUnderAlphaEffect::Enable { reconfigure_alpha: false }]);
        assert!(st.is_active());

        let eff: Vec<_> = st
            .step(WaylandUnderAlphaEvent::Observe {
                needed: false,
                alpha_is_opaque: false,
                client_frame: true,
            })
            .into_iter()
            .collect();
        assert_eq!(eff, [WaylandUnderAlphaEffect::Restore { reconfigure_alpha: false }]);
        assert_eq!(st, WaylandUnderAlpha::Opaque);
    }

    #[test]
    fn unsupported_latches_until_reset_and_suppresses_punch() {
        let mut st = WaylandUnderAlpha::Opaque;
        let _ = st.step(WaylandUnderAlphaEvent::Unsupported);
        assert!(st.is_unsupported());
        assert_eq!(st.preview(true, true, false), None);
        assert!(should_suppress_under_punch(true, Alpha::PreMultiplied, st));
        assert!(should_suppress_under_punch(false, Alpha::PreMultiplied, WaylandUnderAlpha::Opaque));
        assert!(should_suppress_under_punch(true, Alpha::Opaque, WaylandUnderAlpha::Opaque));
        assert!(!should_suppress_under_punch(true, Alpha::PreMultiplied, WaylandUnderAlpha::Active));

        st.reset();
        assert_eq!(st, WaylandUnderAlpha::Opaque);
        assert_eq!(
            st.preview(true, true, false),
            Some(WaylandUnderAlphaEffect::Enable { reconfigure_alpha: true })
        );
    }
}
