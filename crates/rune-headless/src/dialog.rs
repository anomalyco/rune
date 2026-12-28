//! Headless [`Dialog`] and [`AlertDialog`] behavioural primitives.
//!
//! Attaches WAI-ARIA `dialog` / `alertdialog` roles, accessible naming and description
//! (`aria-label`, `aria-description`, `aria-labelledby`, `aria-describedby`), modal focus trap
//! and outside-press / `Escape` dismissal (or non-modal `Escape` dismissal), `close_disabled`
//! locking, optional `focus_return`, and [`dialog_focus_shield`] to keep focused controls inside
//! the dialog active on empty-area presses — without prescribing any visual chrome or design
//! tokens.

use rune::{El, KeyEvent, KeyHandler, Tx, TxHandler, col, el};

use crate::{nonblank, scrim_key};

/// Standard dialog panel sub-element key: `{key}-dialog`.
pub fn dialog_key(key: &str) -> String {
    [key, "-dialog"].concat()
}

/// Standard dialog layer container sub-element key: `{key}-layer`.
pub fn dialog_layer_key(key: &str) -> String {
    [key, "-layer"].concat()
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

macro_rules! dialog_setters {
    () => {};
    ($(#[$m:meta])* [set] $f:ident($p:ident: $T:ty); $($rest:tt)*) => {
        $(#[$m])*
        pub fn $f(mut self, $p: $T) -> Self { self.$f = $p; self }
        dialog_setters!($($rest)*);
    };
    ($(#[$m:meta])* [some] $f:ident($p:ident: $T:ty) => $field:ident; $($rest:tt)*) => {
        $(#[$m])*
        pub fn $f(mut self, $p: $T) -> Self { self.$field = Some($p); self }
        dialog_setters!($($rest)*);
    };
    ($(#[$m:meta])* [nonblank] $f:ident($p:ident: impl Into<String>); $($rest:tt)*) => {
        $(#[$m])*
        pub fn $f(mut self, $p: impl Into<String>) -> Self { self.$f = nonblank($p); self }
        dialog_setters!($($rest)*);
    };
}

macro_rules! alert_dialog_forwarders {
    () => {};
    ($(#[$m:meta])* [s $S:ident] $f:ident($p:ident: $T:ty); $($rest:tt)*) => {
        $(#[$m])*
        pub fn $f<$S: 'static>(mut self, $p: $T) -> Self { self.0 = self.0.$f($p); self }
        alert_dialog_forwarders!($($rest)*);
    };
    ($(#[$m:meta])* [fwd] $f:ident($p:ident: $T:ty); $($rest:tt)*) => {
        $(#[$m])*
        pub fn $f(mut self, $p: $T) -> Self { self.0 = self.0.$f($p); self }
        alert_dialog_forwarders!($($rest)*);
    };
}

enum DialogContent {
    El(El),
    Lazy(Box<dyn FnOnce() -> El>),
}

impl DialogContent {
    fn into_el(self) -> El {
        match self {
            Self::El(content) => content,
            Self::Lazy(render) => render(),
        }
    }
}

/// Headless dialog builder: mounts an unstyled dialog surface into `layer` while `open` is true,
/// pairing WAI-ARIA `dialog` / `alertdialog` semantics with Rune's modal focus trap, backdrop
/// scrim, `Escape` / outside-click dismissal, and optional focus return.
pub struct Dialog {
    key: String,
    content_key: Option<String>,
    open: bool,
    modal: bool,
    click_outside: bool,
    escape_dismiss: bool,
    close_disabled: bool,
    role: &'static str,
    label: Option<String>,
    description: Option<String>,
    labelled_by: Option<String>,
    described_by: Option<String>,
    focus_return: Option<String>,
    modal_scope: Option<String>,
    content: Option<DialogContent>,
    scrim: Option<El>,
    layer_box: Option<El>,
    close: Option<TxHandler>,
    on_key: Option<KeyHandler>,
}

impl Dialog {
    /// Creates a headless dialog keyed `key` (closed by default, modal, outside-click enabled,
    /// `role="dialog"`).
    #[inline]
    pub fn new(key: impl Into<String>) -> Self {
        Self::new_inner(key.into())
    }

    fn new_inner(key: String) -> Self {
        Self {
            key,
            content_key: None,
            open: false,
            modal: true,
            click_outside: true,
            escape_dismiss: true,
            close_disabled: false,
            role: "dialog",
            label: None,
            description: None,
            labelled_by: None,
            described_by: None,
            focus_return: None,
            modal_scope: None,
            content: None,
            scrim: None,
            layer_box: None,
            close: None,
            on_key: None,
        }
    }

    /// Creates a headless alert dialog keyed `key` (`role="alertdialog"`, modal,
    /// `click_outside = false` per WAI-ARIA APG so urgent confirmations are not dismissed by an
    /// accidental outside click).
    #[inline]
    pub fn alert(key: impl Into<String>) -> Self {
        Self::alert_inner(key.into())
    }

    fn alert_inner(key: String) -> Self {
        Self::new_inner(key)
            .role("alertdialog")
            .click_outside(false)
    }

    /// Convenience alias for [`dialog_focus_shield`].
    pub fn focus_shield() -> El {
        dialog_focus_shield()
    }

    dialog_setters! {
        /// Controls whether the dialog (and its modal scrim) is mounted into `layer`.
        [set] open(open: bool);
        /// Whether the dialog opens as a modal (`true` by default). When `false`, no scrim or focus
        /// trap is mounted so background elements remain interactive, outside clicks are ignored, and
        /// `Escape` still triggers [`Self::on_close`] unless [`Self::close_disabled`] is set.
        [set] modal(modal: bool);
        /// Whether primary/secondary clicks outside a modal dialog invoke [`Self::on_close`] (`true`
        /// for [`Dialog::new`], `false` for [`Dialog::alert`]). Ignored for non-modal dialogs.
        [set] click_outside(close: bool);
        /// Whether pressing `Escape` dismisses the dialog (`true` by default). When `false`, modal
        /// dialogs keep their focus trap and optional outside-click dismissal while leaving `Escape`
        /// to the host app's key handling (unless [`Self::close_disabled`] is set), and non-modal
        /// dialogs omit their `Escape` listener.
        [set] escape_dismiss(close: bool);
        /// Locks dismissal while an action is in flight: ignores `Escape` and outside clicks while
        /// keeping the modal focus trap active when `modal` is `true`.
        [set] close_disabled(disabled: bool);
        /// Accessible name (`aria-label`) on the dialog surface (blank values leave it unset so
        /// [`Self::labelled_by`] can take effect).
        [nonblank] label(label: impl Into<String>);
        /// Key of the element whose text names the dialog (`aria-labelledby`).
        [nonblank] labelled_by(key: impl Into<String>);
        /// Key of the element whose text describes the dialog (`aria-describedby`).
        [nonblank] described_by(key: impl Into<String>);
        /// Overrides the dialog panel element's key (defaults to `"{key}-dialog"`; blank restores
        /// the default). The scrim and outer layer remain keyed `"{key}-scrim"` and `"{key}-layer"`.
        [nonblank] content_key(key: impl Into<String>);
        /// Key of the element that should receive keyboard focus when this dialog closes
        /// ([`El::focus_return`]).
        [nonblank] focus_return(trigger_key: impl Into<String>);
        /// Scopes a modal dialog's isolation to the container keyed `host` ([`El::modal_scope`]);
        /// blank restores whole-window isolation. Ignored when [`Self::modal`] is `false`.
        [nonblank] modal_scope(host: impl Into<String>);
        /// Supplies a custom backdrop element for modal dialogs (for example tinted with a theme
        /// scrim colour and overlay motion). Positioned full-window, keyed `{key}-scrim`, and hidden
        /// from assistive technology at build time.
        [some] scrim(scrim: El) => scrim;
        /// Supplies a custom outer layer container wrapping the dialog panel (defaults to a centred
        /// `col()`). Positioned full-window and keyed `{key}-layer` at build time.
        [some] layer_box(container: El) => layer_box;
        /// Installs a pre-erased [`TxHandler`] for dialog dismissal.
        [some] on_close_handler(handler: TxHandler) => close;
        /// Installs a pre-erased [`KeyHandler`] chained onto the dialog panel via
        /// [`El::chain_on_key_handler`], composing with any handler already on [`Self::content`]
        /// and with `Escape` dismissal when it returns `false`.
        [some] on_key_handler(handler: KeyHandler) => on_key;
    }

    /// ARIA role applied to the dialog surface (`"dialog"` by default; blank values are ignored).
    pub fn role(mut self, role: &'static str) -> Self {
        if !role.trim().is_empty() {
            self.role = role;
        }
        self
    }

    /// Accessible description (`aria-description`) on the dialog surface (blank values leave it
    /// unset so [`Self::described_by`] can take effect).
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = nonblank(description);
        self
    }

    /// Supplies the custom dialog panel element mounted into `layer` while open, replacing any
    /// prior content or [`Self::content_with`] closure.
    pub fn content(mut self, content: El) -> Self {
        self.content = Some(DialogContent::El(content));
        self
    }

    /// Supplies the custom dialog panel lazily, deferring `render` until [`Self::build`] and
    /// invoking it only when `open` is true (regardless of whether [`Self::open`] is called before
    /// or after this method).
    pub fn content_with(mut self, render: impl FnOnce() -> El + 'static) -> Self {
        self.content = Some(DialogContent::Lazy(Box::new(render)));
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

    /// Chains a keyboard handler onto the dialog panel via [`El::chain_on_key_handler`],
    /// composing with any handler already on [`Self::content`] and allowing `Escape` dismissal
    /// to run whenever this handler returns `false`.
    pub fn on_key<S: 'static>(
        self,
        f: impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static,
    ) -> Self {
        self.on_key_handler(KeyHandler::new(f))
    }

    fn build_base_panel(&mut self) -> El {
        let panel_key = self.content_key.take().unwrap_or_else(|| dialog_key(&self.key));
        let mut panel = self
            .content
            .take()
            .map_or_else(col, DialogContent::into_el)
            .key(panel_key)
            .role(self.role);
        if let Some(label) = self.label.take() {
            panel = panel.label(label);
        }
        if let Some(description) = self.description.take() {
            panel = panel.description(description);
        }
        if let Some(labelled_by) = self.labelled_by.take() {
            panel = panel.labelled_by(labelled_by);
        }
        if let Some(described_by) = self.described_by.take() {
            panel = panel.described_by(described_by);
        }
        if let Some(trigger) = self.focus_return.take() {
            panel = panel.focus_return(trigger);
        }
        if let Some(on_key) = self.on_key.take() {
            panel = panel.chain_on_key_handler(on_key);
        }
        panel
    }

    /// Decorates and returns the standalone dialog panel element without mounting a backdrop
    /// scrim, outer layer container, or modal focus trap.
    ///
    /// Applies `key` (`{key}-dialog` or [`Self::content_key`]), `role`, `label`, `description`,
    /// `labelled_by`, `described_by`, `focus_return`, and any chained [`Self::on_key`] handler.
    /// Evaluates [`Self::content_with`] unconditionally (ignoring [`Self::open`]) for inline
    /// cards, component previews, or custom-layered surfaces.
    pub fn build_panel(mut self) -> El {
        self.build_base_panel()
    }

    /// When `open` is true, pushes the modal scrim (if modal) and the keyed layer containing the
    /// configured dialog panel into `layer`. Does nothing when closed.
    pub fn build(mut self, layer: &mut Vec<El>) {
        if !self.open {
            return;
        }
        let mut panel = self.build_base_panel();
        if self.modal {
            panel = match (self.close, self.close_disabled) {
                (Some(close), false) => panel
                    .modal_handler(self.click_outside, close)
                    .modal_escape_dismiss(self.escape_dismiss),
                (None, false) if !self.escape_dismiss => {
                    panel.modal_trap().modal_escape_dismiss(false)
                }
                _ => panel.modal_trap(),
            };
            if let Some(scope) = self.modal_scope {
                panel = panel.modal_scope(scope);
            }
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
            if let (Some(close), false, true) =
                (self.close, self.close_disabled, self.escape_dismiss)
            {
                panel = panel.chain_on_escape_handler(close);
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

    alert_dialog_forwarders! {
        /// Controls whether the alert dialog is mounted into `layer`.
        [fwd] open(open: bool);
        /// Whether clicks outside the alert dialog dismiss it (`false` by default).
        [fwd] click_outside(close: bool);
        /// Whether pressing `Escape` dismisses the alert dialog (`true` by default).
        [fwd] escape_dismiss(close: bool);
        /// Locks dismissal while an action is in flight.
        [fwd] close_disabled(disabled: bool);
        /// Accessible name (`aria-label`) on the alert dialog surface.
        [fwd] label(label: impl Into<String>);
        /// Accessible description (`aria-description`) on the alert dialog surface.
        [fwd] description(description: impl Into<String>);
        /// Key of the element whose text names the alert dialog (`aria-labelledby`).
        [fwd] labelled_by(key: impl Into<String>);
        /// Key of the element whose text describes the alert dialog (`aria-describedby`).
        [fwd] described_by(key: impl Into<String>);
        /// Overrides the alert dialog panel element's key (defaults to `"{key}-dialog"`; blank
        /// restores the default).
        [fwd] content_key(key: impl Into<String>);
        /// Key of the element that should receive keyboard focus when this alert dialog closes.
        [fwd] focus_return(trigger_key: impl Into<String>);
        /// Scopes the alert dialog's modal isolation to the container keyed `host`.
        [fwd] modal_scope(host: impl Into<String>);
        /// Supplies the custom alert dialog panel element.
        [fwd] content(content: El);
        /// Supplies the custom alert dialog panel lazily, invoking `render` in [`Self::build`]
        /// only when `open` is true.
        [fwd] content_with(render: impl FnOnce() -> El + 'static);
        /// Supplies a custom backdrop element.
        [fwd] scrim(scrim: El);
        /// Supplies a custom outer layer container wrapping the panel.
        [fwd] layer_box(container: El);
        /// Registers a dismissal callback for `Escape` (and outside clicks when enabled).
        [s S] on_close(f: impl Fn(&mut S) + 'static);
        /// [`Self::on_close`] whose callback also receives [`Tx`].
        [s S] on_close_tx(f: impl Fn(&mut S, &mut Tx) + 'static);
        /// Installs a pre-erased [`TxHandler`] for alert dialog dismissal.
        [fwd] on_close_handler(handler: TxHandler);
        /// Chains a keyboard handler onto the alert dialog panel via [`El::chain_on_key_handler`].
        [s S] on_key(f: impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static);
        /// Installs a pre-erased [`KeyHandler`] chained onto the alert dialog panel.
        [fwd] on_key_handler(handler: KeyHandler);
    }

    /// Unwraps the underlying [`Dialog`] builder.
    pub fn into_dialog(self) -> Dialog {
        self.0
    }

    /// Decorates and returns the standalone alert dialog panel element without mounting a scrim,
    /// outer layer container, or modal focus trap.
    pub fn build_panel(self) -> El {
        self.0.build_panel()
    }

    /// Mounts the alert dialog into `layer` while `open` is true.
    pub fn build(self, layer: &mut Vec<El>) {
        self.0.build(layer);
    }
}

#[cfg(test)]
#[path = "dialog_tests.rs"]
mod tests;
