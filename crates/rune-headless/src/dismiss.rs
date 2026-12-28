//! Outside-press scrim and Escape dismissal helpers for custom overlays and popovers.

use std::fmt;

use rune::{El, Transition, Tx, TxHandler};

use crate::{dismissal_handler, scrim, scrim_handler, scrim_tx};

/// A full-window transparent press target mounted under an open overlay so primary or secondary
/// presses outside dismiss it.
pub fn outside_dismiss<S: 'static>(key: impl Into<String>, on_dismiss: impl Fn(&mut S) + 'static) -> El {
    scrim(key, on_dismiss)
}

/// [`outside_dismiss`] whose callback also receives [`Tx`] for focus, scroll, or announcements.
pub fn outside_dismiss_tx<S: 'static>(key: impl Into<String>, on_dismiss: impl Fn(&mut S, &mut Tx) + 'static) -> El {
    scrim_tx(key, on_dismiss)
}

/// [`outside_dismiss_tx`] accepting a pre-erased [`TxHandler`].
pub fn outside_dismiss_handler(key: impl Into<String>, on_dismiss: TxHandler) -> El {
    scrim_handler(key, on_dismiss)
}

/// Wires `Escape` dismissal onto a non-modal surface using [`El::chain_on_escape`].
pub fn escape_dismiss<S: 'static>(surface: El, on_dismiss: impl Fn(&mut S) + 'static) -> El {
    surface.chain_on_escape(move |s: &mut S, _: &mut Tx| on_dismiss(s))
}

/// [`escape_dismiss`] whose callback also receives [`Tx`].
pub fn escape_dismiss_tx<S: 'static>(surface: El, on_dismiss: impl Fn(&mut S, &mut Tx) + 'static) -> El {
    surface.chain_on_escape(on_dismiss)
}

/// [`escape_dismiss_tx`] accepting a pre-erased [`TxHandler`].
pub fn escape_dismiss_handler(surface: El, on_dismiss: TxHandler) -> El {
    surface.chain_on_escape_handler(on_dismiss)
}

#[derive(Clone)]
enum DismissMode {
    Modal { scrim_key: String, on_dismiss: TxHandler },
    NonModal { scrim_key: String, on_dismiss: TxHandler },
    OutsideOnly { scrim_key: String, on_dismiss: TxHandler },
    EscapeOnly { on_dismiss: TxHandler },
}

/// Composable overlay dismissal pairing an optional outside-press scrim with a surface wrapper
/// (either a modal focus trap with Escape dismissal or a non-modal Escape listener).
#[derive(Clone)]
pub struct Dismiss {
    mode: DismissMode,
    wheel_outside: bool,
    wheel_through: bool,
    hover_passes_below: bool,
    transition: Option<Transition>,
}

impl fmt::Debug for Dismiss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut ds = f.debug_struct("Dismiss");
        match &self.mode {
            DismissMode::Modal { scrim_key, .. } => {
                ds.field("mode", &"Modal").field("scrim_key", scrim_key);
            }
            DismissMode::NonModal { scrim_key, .. } => {
                ds.field("mode", &"NonModal").field("scrim_key", scrim_key);
            }
            DismissMode::OutsideOnly { scrim_key, .. } => {
                ds.field("mode", &"OutsideOnly")
                    .field("scrim_key", scrim_key);
            }
            DismissMode::EscapeOnly { .. } => {
                ds.field("mode", &"EscapeOnly");
            }
        }
        ds.field("wheel_outside", &self.wheel_outside)
            .field("wheel_through", &self.wheel_through)
            .field("transition", &self.transition)
            .finish()
    }
}

impl Dismiss {
    fn from_mode(mode: DismissMode) -> Self {
        Self { mode, wheel_outside: false, wheel_through: false, hover_passes_below: false, transition: None }
    }

    /// Creates a modal dismissal: mounts an outside-press scrim and traps focus inside the
    /// surface with [`El::modal_tx`] (dismissing on Escape and outside presses).
    pub fn modal<S: 'static>(
        scrim_key: impl Into<String>,
        on_dismiss: impl Fn(&mut S) + 'static,
    ) -> Self {
        Self::modal_tx(scrim_key, move |s: &mut S, _: &mut Tx| on_dismiss(s))
    }

    /// [`Self::modal`] whose callback also receives [`Tx`].
    pub fn modal_tx<S: 'static>(
        scrim_key: impl Into<String>,
        on_dismiss: impl Fn(&mut S, &mut Tx) + 'static,
    ) -> Self {
        Self::modal_handler(scrim_key, TxHandler::new(on_dismiss))
    }

    /// [`Self::modal_tx`] accepting a pre-erased [`TxHandler`].
    pub fn modal_handler(scrim_key: impl Into<String>, on_dismiss: TxHandler) -> Self {
        Self::from_mode(DismissMode::Modal { scrim_key: scrim_key.into(), on_dismiss })
    }

    /// Creates a non-modal dismissal: mounts an outside-press scrim and attaches
    /// [`El::chain_on_escape`] without trapping Tab focus.
    pub fn non_modal<S: 'static>(
        scrim_key: impl Into<String>,
        on_dismiss: impl Fn(&mut S) + 'static,
    ) -> Self {
        Self::non_modal_tx(scrim_key, move |s: &mut S, _: &mut Tx| on_dismiss(s))
    }

    /// [`Self::non_modal`] whose callback also receives [`Tx`].
    pub fn non_modal_tx<S: 'static>(
        scrim_key: impl Into<String>,
        on_dismiss: impl Fn(&mut S, &mut Tx) + 'static,
    ) -> Self {
        Self::non_modal_handler(scrim_key, TxHandler::new(on_dismiss))
    }

    /// [`Self::non_modal_tx`] accepting a pre-erased [`TxHandler`].
    pub fn non_modal_handler(scrim_key: impl Into<String>, on_dismiss: TxHandler) -> Self {
        Self::from_mode(DismissMode::NonModal { scrim_key: scrim_key.into(), on_dismiss })
    }

    /// Creates an outside-press-only dismissal: mounts a non-modal outside-press scrim without
    /// attaching [`El::on_escape`] or trapping Tab focus.
    pub fn outside_only<S: 'static>(
        scrim_key: impl Into<String>,
        on_dismiss: impl Fn(&mut S) + 'static,
    ) -> Self {
        Self::outside_only_tx(scrim_key, move |s: &mut S, _: &mut Tx| on_dismiss(s))
    }

    /// [`Self::outside_only`] whose callback also receives [`Tx`].
    pub fn outside_only_tx<S: 'static>(
        scrim_key: impl Into<String>,
        on_dismiss: impl Fn(&mut S, &mut Tx) + 'static,
    ) -> Self {
        Self::outside_only_handler(scrim_key, TxHandler::new(on_dismiss))
    }

    /// [`Self::outside_only_tx`] accepting a pre-erased [`TxHandler`].
    pub fn outside_only_handler(scrim_key: impl Into<String>, on_dismiss: TxHandler) -> Self {
        Self::from_mode(DismissMode::OutsideOnly { scrim_key: scrim_key.into(), on_dismiss })
    }

    /// Creates an Escape-only dismissal without mounting an outside-press scrim.
    pub fn escape_only_tx<S: 'static>(on_dismiss: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        Self::escape_only_handler(TxHandler::new(on_dismiss))
    }

    /// [`Self::escape_only_tx`] accepting a pre-erased [`TxHandler`].
    pub fn escape_only_handler(on_dismiss: TxHandler) -> Self {
        Self::from_mode(DismissMode::EscapeOnly { on_dismiss })
    }

    /// Dismisses the surface on a non-momentum wheel outside it and forwards that wheel to what
    /// lies beneath ([`El::modal_wheel_outside`] for modal surfaces, [`El::wheel_dismiss_below`]
    /// on the scrim for non-modal surfaces).
    pub fn modal_wheel_outside(mut self, enabled: bool) -> Self {
        self.wheel_outside = enabled;
        if enabled { self.wheel_through = false; }
        self
    }

    /// Lets a wheel or trackpad scroll (including momentum) outside the surface scroll what lies
    /// beneath while keeping the surface open ([`El::modal_wheel_through`] plus
    /// [`El::wheel_passes_below`] on the scrim for modal surfaces, [`El::wheel_passes_below`] on
    /// the scrim for non-modal surfaces). Enabling this clears [`Self::modal_wheel_outside`] (and
    /// vice versa).
    pub fn modal_wheel_through(mut self, enabled: bool) -> Self {
        self.wheel_through = enabled;
        if enabled { self.wheel_outside = false; }
        self
    }

    pub(crate) fn hover_passes_below(mut self, enabled: bool) -> Self {
        self.hover_passes_below = enabled;
        self
    }

    /// Sets an enter/exit [`Transition`] on the mounted outside-press scrim (no-op for
    /// Escape-only dismissal without a scrim).
    pub fn transition(mut self, transition: Transition) -> Self {
        self.transition = Some(transition);
        self
    }

    pub(crate) fn transition_if_unset(mut self, transition: Transition) -> Self {
        if self.transition.is_none() {
            self.transition = Some(transition);
        }
        self
    }

    /// Pushes the optional scrim into `layer` and returns `surface` wrapped with modal or
    /// Escape dismissal.
    pub fn mount(self, surface: El, layer: &mut Vec<El>) -> El {
        self.mount_with(surface, None, layer)
    }

    /// Like [`Self::mount`], associating a non-modal outside-press scrim with `anchor_key` via
    /// [`El::anchored_backdrop`] so an enclosing modal adopts the scrim into its live surface and
    /// lifts it above the trigger when mounted earlier in tree order.
    pub fn mount_anchored(self, surface: El, anchor_key: &str, layer: &mut Vec<El>) -> El {
        self.mount_with(surface, Some(anchor_key), layer)
    }

    fn mount_with(self, surface: El, anchor_key: Option<&str>, layer: &mut Vec<El>) -> El {
        let (scrim_el, mut surface, is_modal) = match self.mode {
            DismissMode::Modal { scrim_key, on_dismiss } => {
                let (s, wrap) = dismissal_handler(scrim_key, on_dismiss);
                (Some(s), wrap(surface), true)
            }
            DismissMode::NonModal { scrim_key, on_dismiss } => {
                let s = scrim_handler(scrim_key, on_dismiss.clone());
                (Some(s), surface.chain_on_escape_handler(on_dismiss), false)
            }
            DismissMode::OutsideOnly { scrim_key, on_dismiss } => {
                (Some(scrim_handler(scrim_key, on_dismiss)), surface, false)
            }
            DismissMode::EscapeOnly { on_dismiss } => {
                (None, surface.chain_on_escape_handler(on_dismiss), false)
            }
        };
        if let Some(mut s) = scrim_el {
            if !is_modal {
                if let Some(key) = anchor_key {
                    s = s.anchored_backdrop(key);
                }
                if self.wheel_outside && !self.wheel_through {
                    s = s.wheel_dismiss_below(true);
                }
                if self.hover_passes_below {
                    s = s.hover_passes_below();
                }
            }
            if self.wheel_through {
                s = s.wheel_passes_below();
            }
            if let Some(t) = self.transition {
                s = s.transition(t);
            }
            layer.push(s);
        }
        if is_modal {
            if self.wheel_through {
                surface = surface.modal_wheel_through(true);
            } else if self.wheel_outside {
                surface = surface.modal_wheel_outside(true);
            }
        }
        surface
    }
}

/// Convenience constructor for [`Dismiss::modal`].
pub fn modal_dismiss<S: 'static>(scrim_key: impl Into<String>, on_dismiss: impl Fn(&mut S) + 'static) -> Dismiss {
    Dismiss::modal(scrim_key, on_dismiss)
}

/// Convenience constructor for [`Dismiss::modal_tx`].
pub fn modal_dismiss_tx<S: 'static>(
    scrim_key: impl Into<String>,
    on_dismiss: impl Fn(&mut S, &mut Tx) + 'static,
) -> Dismiss {
    Dismiss::modal_tx(scrim_key, on_dismiss)
}

/// Convenience constructor for [`Dismiss::modal_handler`].
pub fn modal_dismiss_handler(scrim_key: impl Into<String>, on_dismiss: TxHandler) -> Dismiss {
    Dismiss::modal_handler(scrim_key, on_dismiss)
}

#[cfg(test)]
#[path = "dismiss_tests.rs"]
mod tests;
