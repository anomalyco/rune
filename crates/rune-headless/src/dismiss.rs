//! Outside-press scrim and Escape dismissal helpers for custom overlays and popovers.

use rune::{El, Transition, Tx, TxHandler};

use crate::{dismissal, dismissal_handler, dismissal_tx, scrim, scrim_handler, scrim_tx};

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

/// Composable overlay dismissal pairing an optional outside-press scrim with a surface wrapper
/// (either a modal focus trap with Escape dismissal or a non-modal Escape listener).
pub struct Dismiss {
    scrim: Option<El>,
    wrap: Box<dyn FnOnce(El) -> El>,
    wheel_outside: bool,
    is_modal: bool,
    transition: Option<Transition>,
}

impl Dismiss {
    /// Creates a modal dismissal: mounts an outside-press scrim and traps focus inside the
    /// surface with [`El::modal_tx`] (dismissing on Escape and outside presses).
    pub fn modal<S: 'static>(scrim_key: impl Into<String>, on_dismiss: impl Fn(&mut S) + 'static) -> Self {
        let (s, wrap) = dismissal(scrim_key.into(), on_dismiss);
        Self { scrim: Some(s), wrap, wheel_outside: false, is_modal: true, transition: None }
    }

    /// [`Self::modal`] whose callback also receives [`Tx`].
    pub fn modal_tx<S: 'static>(scrim_key: impl Into<String>, on_dismiss: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        let (s, wrap) = dismissal_tx(scrim_key.into(), on_dismiss);
        Self { scrim: Some(s), wrap, wheel_outside: false, is_modal: true, transition: None }
    }

    /// [`Self::modal_tx`] accepting a pre-erased [`TxHandler`].
    pub fn modal_handler(scrim_key: impl Into<String>, on_dismiss: TxHandler) -> Self {
        let (s, wrap) = dismissal_handler(scrim_key.into(), on_dismiss);
        Self { scrim: Some(s), wrap, wheel_outside: false, is_modal: true, transition: None }
    }

    /// Creates a non-modal dismissal: mounts an outside-press scrim and attaches
    /// [`El::chain_on_escape`] without trapping Tab focus.
    pub fn non_modal<S: 'static>(scrim_key: impl Into<String>, on_dismiss: impl Fn(&mut S) + 'static) -> Self {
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
        let outside = on_dismiss.clone();
        Self {
            scrim: Some(scrim_handler(scrim_key, outside)),
            wrap: Box::new(move |e: El| e.chain_on_escape_handler(on_dismiss)),
            wheel_outside: false,
            is_modal: false,
            transition: None,
        }
    }

    /// Creates an outside-press-only dismissal: mounts a non-modal outside-press scrim without
    /// attaching [`El::on_escape`] or trapping Tab focus.
    pub fn outside_only<S: 'static>(scrim_key: impl Into<String>, on_dismiss: impl Fn(&mut S) + 'static) -> Self {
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
        Self {
            scrim: Some(scrim_handler(scrim_key, on_dismiss)),
            wrap: Box::new(std::convert::identity),
            wheel_outside: false,
            is_modal: false,
            transition: None,
        }
    }

    /// Creates an Escape-only dismissal without mounting an outside-press scrim.
    pub fn escape_only_tx<S: 'static>(on_dismiss: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        Self::escape_only_handler(TxHandler::new(on_dismiss))
    }

    /// [`Self::escape_only_tx`] accepting a pre-erased [`TxHandler`].
    pub fn escape_only_handler(on_dismiss: TxHandler) -> Self {
        Self {
            scrim: None,
            wrap: Box::new(move |e: El| e.chain_on_escape_handler(on_dismiss)),
            wheel_outside: false,
            is_modal: false,
            transition: None,
        }
    }

    /// Dismisses the surface on a non-momentum wheel outside it and forwards that wheel to what
    /// lies beneath ([`El::modal_wheel_outside`] for modal surfaces, [`El::wheel_dismiss_below`]
    /// on the scrim for non-modal surfaces).
    pub fn modal_wheel_outside(mut self, enabled: bool) -> Self {
        self.wheel_outside = enabled;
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
        if let Some(mut s) = self.scrim {
            if !self.is_modal {
                if let Some(key) = anchor_key {
                    s = s.anchored_backdrop(key);
                }
                if self.wheel_outside {
                    s = s.wheel_dismiss_below(true);
                }
            }
            if let Some(t) = self.transition {
                s = s.transition(t);
            }
            layer.push(s);
        }
        let mut surface = (self.wrap)(surface);
        if self.wheel_outside && self.is_modal {
            surface = surface.modal_wheel_outside(true);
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
