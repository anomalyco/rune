//! Headless anchored [`Popover`] primitive: pairs a caller-supplied trigger [`El`] with a
//! caller-supplied floating surface [`El`], ARIA popup attributes, floating placement, focus
//! return, and optional outside-press / Escape dismissal without any default visual chrome.

use rune::{El, HasPopup, Tx, row};

use super::dismiss::Dismiss;
use super::floating::FloatingPlacement;
use crate::overlays::overlay::{content_key, scrim_key, trigger_key};
use crate::{Placement, nonblank};

/// Headless anchored popover builder.
///
/// Renders the trigger in place (wrapped in a keyed anchor with `aria-expanded`, `aria-haspopup`,
/// and `aria-controls`) and, while `open` is true, pushes the caller's unstyled content surface
/// (plus any dismiss scrim) into `layer` for mounting with [`crate::root`].
pub struct Popover {
    key: String,
    trigger: Option<El>,
    content: Option<El>,
    open: bool,
    floating: FloatingPlacement,
    role: &'static str,
    has_popup: Option<HasPopup>,
    controls: bool,
    label: Option<String>,
    description: Option<String>,
    modal: bool,
    modal_wheel_outside: bool,
    focus_return: bool,
    dismiss: Option<Dismiss>,
    on_close_kind: Option<CloseKind>,
}

enum CloseKind {
    Modal(Box<dyn FnOnce(String) -> Dismiss>),
    NonModal(Box<dyn FnOnce(String) -> Dismiss>),
}

impl Popover {
    /// Creates a headless popover keyed `key` (closed by default, modal dismissal, `BottomStart`
    /// placement, `role="dialog"`, `aria-haspopup="dialog"`).
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            trigger: None,
            content: None,
            open: false,
            floating: FloatingPlacement::new(Placement::BottomStart),
            role: "dialog",
            has_popup: Some(HasPopup::Dialog),
            controls: true,
            label: None,
            description: None,
            modal: true,
            modal_wheel_outside: false,
            focus_return: true,
            dismiss: None,
            on_close_kind: None,
        }
    }

    /// Sets the custom trigger element rendered in place.
    pub fn trigger(mut self, trigger: El) -> Self {
        self.trigger = Some(trigger);
        self
    }

    /// Sets the custom surface element mounted into `layer` while open.
    pub fn content(mut self, content: El) -> Self {
        self.content = Some(content);
        self
    }

    /// Sets the custom surface element lazily, invoking `render` only when `open` is true.
    pub fn content_with(mut self, render: impl FnOnce() -> El) -> Self {
        if self.open {
            self.content = Some(render());
        }
        self
    }

    /// Controls whether the floating content is mounted.
    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    /// Preferred placement relative to the trigger (keeps existing gap and collision options).
    pub fn placement(mut self, placement: Placement) -> Self {
        let gap = self.floating.gap_points();
        self.floating = FloatingPlacement::new(placement).gap(gap);
        self
    }

    /// Distance in points between trigger and floating content (default `4.0`).
    pub fn gap(mut self, gap: f32) -> Self {
        self.floating = self.floating.gap(gap);
        self
    }

    /// Full [`FloatingPlacement`] configuration (placement, gap, boundary, fit, rounding).
    pub fn floating(mut self, floating: FloatingPlacement) -> Self {
        self.floating = floating;
        self
    }

    /// ARIA role applied to the floating content surface (default `"dialog"`).
    pub fn role(mut self, role: &'static str) -> Self {
        self.role = role;
        self
    }

    /// Value for `aria-haspopup` on the trigger (default `Some(HasPopup::Dialog)`).
    pub fn has_popup(mut self, popup: Option<HasPopup>) -> Self {
        self.has_popup = popup;
        self
    }

    /// Whether the trigger sets `aria-controls` to the floating surface key while open
    /// (default `true`).
    pub fn controls(mut self, enabled: bool) -> Self {
        self.controls = enabled;
        self
    }

    /// Accessible label on the floating surface.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = nonblank(label);
        self
    }

    /// Accessible description on the floating surface.
    pub fn description(mut self, desc: impl Into<String>) -> Self {
        self.description = Some(desc.into());
        self
    }

    /// Whether dismissal uses a modal focus trap (`true`, default) or a non-modal Escape listener
    /// plus outside-press scrim (`false`). Set before [`Self::on_close`] or [`Self::on_close_tx`],
    /// or supply a custom [`Dismiss`] via [`Self::dismiss`].
    pub fn modal(mut self, modal: bool) -> Self {
        self.modal = modal;
        self
    }

    /// Dismisses a modal popover on outside wheel events and forwards them beneath.
    pub fn modal_wheel_outside(mut self, enabled: bool) -> Self {
        self.modal_wheel_outside = enabled;
        self
    }

    /// Whether closing the popover returns keyboard focus to the trigger anchor (default `true`).
    pub fn focus_return(mut self, enabled: bool) -> Self {
        self.focus_return = enabled;
        self
    }

    /// Supplies a custom [`Dismiss`] strategy directly.
    pub fn dismiss(mut self, dismiss: Dismiss) -> Self {
        self.dismiss = Some(dismiss);
        self.on_close_kind = None;
        self
    }

    /// Registers a close callback for outside presses and Escape.
    pub fn on_close<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.dismiss = None;
        self.on_close_kind = Some(if self.modal {
            CloseKind::Modal(Box::new(move |k| Dismiss::modal(k, f)))
        } else {
            CloseKind::NonModal(Box::new(move |k| Dismiss::non_modal(k, f)))
        });
        self
    }

    /// Registers a close callback receiving [`Tx`] for outside presses and Escape.
    pub fn on_close_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.dismiss = None;
        self.on_close_kind = Some(if self.modal {
            CloseKind::Modal(Box::new(move |k| Dismiss::modal_tx(k, f)))
        } else {
            CloseKind::NonModal(Box::new(move |k| Dismiss::non_modal_tx(k, f)))
        });
        self
    }

    /// Returns the keyed trigger wrapper and, when open, pushes the anchored floating surface (and
    /// any dismiss scrim) into `layer`.
    pub fn build(self, layer: &mut Vec<El>) -> El {
        let anchor_key = trigger_key(&self.key);
        let panel_key = content_key(&self.key);
        let open = self.open;
        let has_popup = self.has_popup;

        let controls = self.controls;
        let trigger = self.trigger.map(|mut t| {
            t = t.expanded(open);
            if let Some(p) = has_popup {
                t = t.has_popup(p);
            }
            if open && controls {
                t = t.controls(panel_key.clone());
            }
            t
        });
        let anchor = row().key(anchor_key.clone()).children(trigger);
        if !open {
            return anchor;
        }

        let mut surface = self.content.unwrap_or_else(rune::el).key(panel_key).role(self.role);
        if let Some(label) = self.label {
            surface = surface.label(label);
        }
        if let Some(desc) = self.description {
            surface = surface.description(desc);
        }
        if self.focus_return {
            surface = surface.focus_return(&anchor_key);
        }

        let dismiss = self.dismiss.or_else(|| {
            let sk = scrim_key(&self.key);
            self.on_close_kind.map(|kind| match kind {
                CloseKind::Modal(f) | CloseKind::NonModal(f) => f(sk),
            })
        });
        if let Some(mut d) = dismiss {
            if self.modal_wheel_outside {
                d = d.modal_wheel_outside(true);
            }
            surface = d.mount(surface, layer);
        }

        layer.push(self.floating.apply(surface, &anchor_key));
        anchor
    }
}
