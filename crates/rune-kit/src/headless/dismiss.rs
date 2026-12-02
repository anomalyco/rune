//! Outside-press scrim and Escape dismissal helpers for custom overlays and popovers.

use std::rc::Rc;

use rune::{El, Tx};

use crate::overlays::overlay::{dismissal, dismissal_tx};
use crate::{scrim, scrim_tx};

/// A full-window transparent press target mounted under an open overlay so primary or secondary
/// presses outside dismiss it.
pub fn outside_dismiss<S: 'static>(key: impl Into<String>, on_dismiss: impl Fn(&mut S) + 'static) -> El {
    scrim(key, on_dismiss)
}

/// [`outside_dismiss`] whose callback also receives [`Tx`] for focus, scroll, or announcements.
pub fn outside_dismiss_tx<S: 'static>(key: impl Into<String>, on_dismiss: impl Fn(&mut S, &mut Tx) + 'static) -> El {
    scrim_tx(key, on_dismiss)
}

/// Wires `Escape` dismissal onto a non-modal surface using [`El::on_escape`].
pub fn escape_dismiss<S: 'static>(surface: El, on_dismiss: impl Fn(&mut S) + 'static) -> El {
    surface.on_escape(move |s: &mut S, _: &mut Tx| on_dismiss(s))
}

/// [`escape_dismiss`] whose callback also receives [`Tx`].
pub fn escape_dismiss_tx<S: 'static>(surface: El, on_dismiss: impl Fn(&mut S, &mut Tx) + 'static) -> El {
    surface.on_escape(on_dismiss)
}

/// Composable overlay dismissal pairing an optional outside-press scrim with a surface wrapper
/// (either a modal focus trap with Escape dismissal or a non-modal Escape listener).
pub struct Dismiss {
    scrim: Option<El>,
    wrap: Box<dyn FnOnce(El) -> El>,
    wheel_outside: bool,
}

impl Dismiss {
    /// Creates a modal dismissal: mounts an outside-press scrim and traps focus inside the
    /// surface with [`El::modal_tx`] (dismissing on Escape and outside presses).
    pub fn modal<S: 'static>(scrim_key: impl Into<String>, on_dismiss: impl Fn(&mut S) + 'static) -> Self {
        let (s, wrap) = dismissal(scrim_key.into(), on_dismiss);
        Self { scrim: Some(s), wrap, wheel_outside: false }
    }

    /// [`Self::modal`] whose callback also receives [`Tx`].
    pub fn modal_tx<S: 'static>(scrim_key: impl Into<String>, on_dismiss: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        let (s, wrap) = dismissal_tx(scrim_key.into(), on_dismiss);
        Self { scrim: Some(s), wrap, wheel_outside: false }
    }

    /// Creates a non-modal dismissal: mounts an outside-press scrim and attaches
    /// [`El::on_escape`] without trapping Tab focus.
    pub fn non_modal<S: 'static>(scrim_key: impl Into<String>, on_dismiss: impl Fn(&mut S) + 'static) -> Self {
        Self::non_modal_tx(scrim_key, move |s: &mut S, _: &mut Tx| on_dismiss(s))
    }

    /// [`Self::non_modal`] whose callback also receives [`Tx`].
    pub fn non_modal_tx<S: 'static>(
        scrim_key: impl Into<String>,
        on_dismiss: impl Fn(&mut S, &mut Tx) + 'static,
    ) -> Self {
        let cb = Rc::new(on_dismiss);
        let outside = cb.clone();
        Self {
            scrim: Some(scrim_tx(scrim_key, move |s: &mut S, tx: &mut Tx| outside(s, tx))),
            wrap: Box::new(move |e: El| e.on_escape(move |s: &mut S, tx: &mut Tx| cb(s, tx))),
            wheel_outside: false,
        }
    }

    /// Creates an Escape-only dismissal without mounting an outside-press scrim.
    pub fn escape_only_tx<S: 'static>(on_dismiss: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        Self {
            scrim: None,
            wrap: Box::new(move |e: El| e.on_escape(on_dismiss)),
            wheel_outside: false,
        }
    }

    /// Dismisses a modal surface on a non-momentum wheel outside it and forwards that wheel to
    /// what lies beneath ([`El::modal_wheel_outside`]).
    pub fn modal_wheel_outside(mut self, enabled: bool) -> Self {
        self.wheel_outside = enabled;
        self
    }

    /// Pushes the optional scrim into `layer` and returns `surface` wrapped with modal or
    /// Escape dismissal.
    pub fn mount(self, surface: El, layer: &mut Vec<El>) -> El {
        if let Some(s) = self.scrim {
            layer.push(s);
        }
        let mut surface = (self.wrap)(surface);
        if self.wheel_outside {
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
