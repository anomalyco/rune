//! Headless [`Dialog`] and [`AlertDialog`] behavioural primitives.
//!
//! Attaches WAI-ARIA `dialog` / `alertdialog` roles, accessible naming and description
//! (`aria-label`, `aria-description`, `aria-labelledby`, `aria-describedby`), modal focus trap
//! and outside-press / `Escape` dismissal (or non-modal `Escape` dismissal), `close_disabled`
//! locking, optional `focus_return`, and [`dialog_focus_shield`] to keep focused controls inside
//! the dialog active on empty-area presses — without prescribing any visual chrome or design
//! tokens.

use rune::{El, Tx, TxHandler, col, el};

use crate::{nonblank, scrim_key};

/// Standard dialog panel sub-element key: `{key}-dialog`.
pub fn dialog_key(key: &str) -> String {
    format!("{key}-dialog")
}

/// Standard dialog layer container sub-element key: `{key}-layer`.
pub fn dialog_layer_key(key: &str) -> String {
    format!("{key}-layer")
}

/// Full-panel sibling shield mounted below dialog header/body/footer content so presses on empty
/// space or static text keep the currently focused control (such as a text field) focused instead
/// of blurring it and triggering modal focus rescue onto the first button.
///
/// Interactive descendants (focusable buttons, `on_key` containers, focusable scroll views, and
/// selectable text) sit above the shield in paint/hit order and continue taking focus and
/// selection normally.
pub fn dialog_focus_shield() -> El {
    el().key("surface-shield")
        .role("none")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .a11y_hidden()
        .focusable(false)
        .preserve_focus_on_press(true)
        .on_press(TxHandler::any(|tx| tx.live_only()))
}

/// Headless dialog builder: mounts an unstyled dialog surface into `layer` while `open` is true,
/// pairing WAI-ARIA `dialog` / `alertdialog` semantics with Rune's modal focus trap, backdrop
/// scrim, `Escape` / outside-click dismissal, and optional focus return.
pub struct Dialog {
    key: String,
    open: bool,
    modal: bool,
    click_outside: bool,
    close_disabled: bool,
    role: &'static str,
    label: Option<String>,
    description: Option<String>,
    labelled_by: Option<String>,
    described_by: Option<String>,
    focus_return: Option<String>,
    content: Option<El>,
    scrim: Option<El>,
    layer_box: Option<El>,
    close: Option<TxHandler>,
}

impl Dialog {
    /// Creates a headless dialog keyed `key` (closed by default, modal, outside-click enabled,
    /// `role="dialog"`).
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            open: false,
            modal: true,
            click_outside: true,
            close_disabled: false,
            role: "dialog",
            label: None,
            description: None,
            labelled_by: None,
            described_by: None,
            focus_return: None,
            content: None,
            scrim: None,
            layer_box: None,
            close: None,
        }
    }

    /// Creates a headless alert dialog keyed `key` (`role="alertdialog"`, modal,
    /// `click_outside = false` per WAI-ARIA APG so urgent confirmations are not dismissed by an
    /// accidental outside click).
    pub fn alert(key: impl Into<String>) -> Self {
        Self::new(key).role("alertdialog").click_outside(false)
    }

    /// Convenience alias for [`dialog_focus_shield`].
    pub fn focus_shield() -> El {
        dialog_focus_shield()
    }

    /// Controls whether the dialog (and its modal scrim) is mounted into `layer`.
    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    /// Whether the dialog opens as a modal (`true` by default). When `false`, no scrim or focus
    /// trap is mounted so background elements remain interactive, outside clicks are ignored, and
    /// `Escape` still triggers [`Self::on_close`] unless [`Self::close_disabled`] is set.
    pub fn modal(mut self, modal: bool) -> Self {
        self.modal = modal;
        self
    }

    /// Whether primary/secondary clicks outside a modal dialog invoke [`Self::on_close`] (`true`
    /// for [`Dialog::new`], `false` for [`Dialog::alert`]). Ignored for non-modal dialogs.
    pub fn click_outside(mut self, close: bool) -> Self {
        self.click_outside = close;
        self
    }

    /// Locks dismissal while an action is in flight: ignores `Escape` and outside clicks while
    /// keeping the modal focus trap active when `modal` is `true`.
    pub fn close_disabled(mut self, disabled: bool) -> Self {
        self.close_disabled = disabled;
        self
    }

    /// ARIA role applied to the dialog surface (`"dialog"` by default; blank values are ignored).
    pub fn role(mut self, role: &'static str) -> Self {
        if !role.trim().is_empty() {
            self.role = role;
        }
        self
    }

    /// Accessible name (`aria-label`) on the dialog surface (blank values leave it unset so
    /// [`Self::labelled_by`] can take effect).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = nonblank(label);
        self
    }

    /// Accessible description (`aria-description`) on the dialog surface.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Key of the element whose text names the dialog (`aria-labelledby`).
    pub fn labelled_by(mut self, key: impl Into<String>) -> Self {
        self.labelled_by = nonblank(key);
        self
    }

    /// Key of the element whose text describes the dialog (`aria-describedby`).
    pub fn described_by(mut self, key: impl Into<String>) -> Self {
        self.described_by = nonblank(key);
        self
    }

    /// Key of the element that should receive keyboard focus when this dialog closes
    /// ([`El::focus_return`]).
    pub fn focus_return(mut self, trigger_key: impl Into<String>) -> Self {
        self.focus_return = nonblank(trigger_key);
        self
    }

    /// Supplies the custom dialog panel element mounted into `layer` while open.
    pub fn content(mut self, content: El) -> Self {
        self.content = Some(content);
        self
    }

    /// Supplies the custom dialog panel lazily, invoking `render` only when `open` is true.
    pub fn content_with(mut self, render: impl FnOnce() -> El) -> Self {
        if self.open {
            self.content = Some(render());
        }
        self
    }

    /// Supplies a custom backdrop element for modal dialogs (for example tinted with a theme
    /// scrim colour and overlay motion). Positioned full-window, keyed `{key}-scrim`, and hidden
    /// from assistive technology at build time.
    pub fn scrim(mut self, scrim: El) -> Self {
        self.scrim = Some(scrim);
        self
    }

    /// Supplies a custom outer layer container wrapping the dialog panel (defaults to a centred
    /// `col()`). Positioned full-window and keyed `{key}-layer` at build time.
    pub fn layer_box(mut self, container: El) -> Self {
        self.layer_box = Some(container);
        self
    }

    /// Registers a dismissal callback for `Escape` and (on modal dialogs with
    /// [`Self::click_outside`]) outside clicks. May be called before or after [`Self::modal`],
    /// [`Self::click_outside`], or [`Self::close_disabled`].
    pub fn on_close<S: 'static>(self, f: impl Fn(&mut S) + 'static) -> Self {
        self.on_close_handler(TxHandler::new(move |s: &mut S, _: &mut Tx| f(s)))
    }

    /// [`Self::on_close`] whose callback also receives [`Tx`] so dismissal can focus, scroll, or
    /// announce in the same commit.
    pub fn on_close_tx<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_close_handler(TxHandler::new(f))
    }

    /// Installs a pre-erased [`TxHandler`] for dialog dismissal.
    pub fn on_close_handler(mut self, handler: TxHandler) -> Self {
        self.close = Some(handler);
        self
    }

    /// When `open` is true, pushes the modal scrim (if modal) and the keyed layer containing the
    /// configured dialog panel into `layer`. Does nothing when closed.
    pub fn build(self, layer: &mut Vec<El>) {
        if !self.open {
            return;
        }
        let mut panel = self
            .content
            .unwrap_or_else(col)
            .key(dialog_key(&self.key))
            .role(self.role);
        if let Some(label) = self.label {
            panel = panel.label(label);
        }
        if let Some(description) = self.description {
            panel = panel.description(description);
        }
        if let Some(labelled_by) = self.labelled_by {
            panel = panel.labelled_by(labelled_by);
        }
        if let Some(described_by) = self.described_by {
            panel = panel.described_by(described_by);
        }
        if let Some(trigger) = self.focus_return {
            panel = panel.focus_return(trigger);
        }
        if self.modal {
            panel = match (self.close, self.close_disabled) {
                (Some(close), false) => panel.modal_handler(self.click_outside, close),
                _ => panel.modal_trap(),
            };
            let backdrop = self
                .scrim
                .unwrap_or_else(el)
                .key(scrim_key(&self.key))
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .a11y_hidden();
            layer.push(backdrop);
        } else {
            panel = panel.hit();
            if let (Some(close), false) = (self.close, self.close_disabled) {
                panel = panel.on_escape_handler(close);
            }
        }
        let container = self
            .layer_box
            .unwrap_or_else(|| col().center())
            .key(dialog_layer_key(&self.key))
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .child(panel);
        layer.push(container);
    }
}

/// Headless alert dialog builder (`role="alertdialog"`, modal, `click_outside = false` by
/// default). Thin wrapper around [`Dialog::alert`].
pub struct AlertDialog(Dialog);

impl AlertDialog {
    /// Creates a headless alert dialog keyed `key`.
    pub fn new(key: impl Into<String>) -> Self {
        Self(Dialog::alert(key))
    }

    /// Controls whether the alert dialog is mounted into `layer`.
    pub fn open(mut self, open: bool) -> Self {
        self.0 = self.0.open(open);
        self
    }

    /// Whether clicks outside the alert dialog dismiss it (`false` by default).
    pub fn click_outside(mut self, close: bool) -> Self {
        self.0 = self.0.click_outside(close);
        self
    }

    /// Locks dismissal while an action is in flight.
    pub fn close_disabled(mut self, disabled: bool) -> Self {
        self.0 = self.0.close_disabled(disabled);
        self
    }

    /// Accessible name (`aria-label`) on the alert dialog surface.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.0 = self.0.label(label);
        self
    }

    /// Accessible description (`aria-description`) on the alert dialog surface.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.0 = self.0.description(description);
        self
    }

    /// Key of the element whose text names the alert dialog (`aria-labelledby`).
    pub fn labelled_by(mut self, key: impl Into<String>) -> Self {
        self.0 = self.0.labelled_by(key);
        self
    }

    /// Key of the element whose text describes the alert dialog (`aria-describedby`).
    pub fn described_by(mut self, key: impl Into<String>) -> Self {
        self.0 = self.0.described_by(key);
        self
    }

    /// Key of the element that should receive keyboard focus when this alert dialog closes.
    pub fn focus_return(mut self, trigger_key: impl Into<String>) -> Self {
        self.0 = self.0.focus_return(trigger_key);
        self
    }

    /// Supplies the custom alert dialog panel element.
    pub fn content(mut self, content: El) -> Self {
        self.0 = self.0.content(content);
        self
    }

    /// Supplies the custom alert dialog panel lazily when `open` is true.
    pub fn content_with(mut self, render: impl FnOnce() -> El) -> Self {
        self.0 = self.0.content_with(render);
        self
    }

    /// Supplies a custom backdrop element.
    pub fn scrim(mut self, scrim: El) -> Self {
        self.0 = self.0.scrim(scrim);
        self
    }

    /// Supplies a custom outer layer container wrapping the panel.
    pub fn layer_box(mut self, container: El) -> Self {
        self.0 = self.0.layer_box(container);
        self
    }

    /// Registers a dismissal callback for `Escape` (and outside clicks when enabled).
    pub fn on_close<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.0 = self.0.on_close(f);
        self
    }

    /// [`Self::on_close`] whose callback also receives [`Tx`].
    pub fn on_close_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.0 = self.0.on_close_tx(f);
        self
    }

    /// Installs a pre-erased [`TxHandler`] for alert dialog dismissal.
    pub fn on_close_handler(mut self, handler: TxHandler) -> Self {
        self.0 = self.0.on_close_handler(handler);
        self
    }

    /// Unwraps the underlying [`Dialog`] builder.
    pub fn into_dialog(self) -> Dialog {
        self.0
    }

    /// Mounts the alert dialog into `layer` while `open` is true.
    pub fn build(self, layer: &mut Vec<El>) {
        self.0.build(layer);
    }
}

#[cfg(test)]
#[path = "dialog_tests.rs"]
mod tests;
