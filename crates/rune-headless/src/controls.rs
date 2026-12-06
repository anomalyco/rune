//! Headless single controls ([`Button`], [`Toggle`], [`Switch`], [`Checkbox`]) that attach
//! WAI-ARIA roles, states, keyboard activation, and disabled-safe handlers to caller-supplied
//! [`El`] visuals without prescribing any visual chrome.

use rune::{El, HasPopup, Tx, TxHandler};

use crate::{Acts, format_shortcut, nonblank};

/// Headless button wrapping an arbitrary visual [`El`] with `role="button"`, focusability,
/// keyboard activation (`Space` and optional `Enter`), ARIA states (`aria-expanded`,
/// `aria-pressed`, `aria-controls`, `aria-haspopup`), and disabled-safe press handling.
pub struct Button {
    content: El,
    label: Option<String>,
    description: Option<String>,
    shortcut: Option<String>,
    expanded: Option<bool>,
    pressed: Option<bool>,
    controls: Option<String>,
    has_popup: Option<HasPopup>,
    disabled: bool,
    aria_disabled: bool,
    return_activates: bool,
    acts: Acts,
}

impl Button {
    /// Wraps `content` with headless button behaviour and ARIA semantics.
    pub fn new(content: El) -> Self {
        Self {
            content,
            label: None,
            description: None,
            shortcut: None,
            expanded: None,
            pressed: None,
            controls: None,
            has_popup: None,
            disabled: false,
            aria_disabled: false,
            return_activates: true,
            acts: Acts::default(),
        }
    }

    /// Accessible name (`aria-label`).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = nonblank(label);
        self
    }

    /// Accessible description (`aria-description`).
    pub fn description(mut self, desc: impl Into<String>) -> Self {
        self.description = Some(desc.into());
        self
    }

    /// Shortcut hint exposed to assistive technology (accepts display text or accelerator syntax).
    pub fn shortcut(mut self, shortcut: impl Into<String>) -> Self {
        self.shortcut = nonblank(shortcut);
        self
    }

    /// Disclosure / popup open state (`aria-expanded`).
    pub fn expanded(mut self, open: bool) -> Self {
        self.expanded = Some(open);
        self
    }

    /// Toggle button pressed state (`aria-pressed`).
    pub fn pressed(mut self, pressed: bool) -> Self {
        self.pressed = Some(pressed);
        self
    }

    /// Key of the element controlled by this button (`aria-controls`).
    pub fn controls(mut self, key: impl Into<String>) -> Self {
        self.controls = nonblank(key);
        self
    }

    /// Kind of popup triggered by this button (`aria-haspopup`).
    pub fn has_popup(mut self, kind: HasPopup) -> Self {
        self.has_popup = Some(kind);
        self
    }

    /// Hard-disables the button: removes it from Tab order, marks it disabled to assistive
    /// technology, and drops press handlers.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Marks the button `aria-disabled` while keeping it focusable (WAI-ARIA focusable disabled
    /// pattern), still dropping press handlers.
    pub fn aria_disabled(mut self, disabled: bool) -> Self {
        self.aria_disabled = disabled;
        self
    }

    /// Whether `Enter` activates this button while focused in addition to `Space` (default `true`).
    pub fn press_on_return(mut self, enabled: bool) -> Self {
        self.return_activates = enabled;
        self
    }

    /// Press handler (invoked on click, `Space`, and `Enter` when enabled).
    pub fn on_press<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.acts.press(f);
        self
    }

    /// Press handler receiving [`Tx`].
    pub fn on_press_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.acts.press_tx(f);
        self
    }

    /// State-independent press handler.
    pub fn on_press_tx_any(mut self, f: impl Fn(&mut Tx) + 'static) -> Self {
        self.acts.press_tx_any(f);
        self
    }

    /// Installs a pre-erased [`TxHandler`] for press events (dropped when disabled or
    /// `aria_disabled`).
    pub fn on_press_handler(mut self, handler: TxHandler) -> Self {
        self.acts.press_handler(handler);
        self
    }

    /// Replaces any queued press handlers with those collected in `acts`.
    pub fn with_acts(mut self, acts: Acts) -> Self {
        self.acts = acts;
        self
    }

    /// Returns the caller's [`El`] decorated with headless button behaviour and ARIA attributes.
    pub fn build(self) -> El {
        let interactive = !self.disabled && !self.aria_disabled;
        let mut e = self.content.role("button");
        if let Some(label) = self.label {
            e = e.label(label);
        }
        if let Some(desc) = self.description {
            e = e.description(desc);
        }
        if let Some(sc) = self.shortcut.as_deref().map(format_shortcut).filter(|s| !s.is_empty()) {
            e = e.shortcut_hint(sc);
        }
        if let Some(open) = self.expanded {
            e = e.expanded(open);
        }
        if let Some(pressed) = self.pressed {
            e = e.checked(pressed);
        }
        if let Some(controls) = self.controls {
            e = e.controls(controls);
        }
        if let Some(popup) = self.has_popup {
            e = e.has_popup(popup);
        }
        if self.disabled {
            e = e.focusable(false).disabled(true);
        } else if self.aria_disabled {
            e = e.focusable(true).aria_disabled(true);
        } else {
            e = e.focusable(true).disabled(false);
            if self.return_activates {
                e = e.press_on_return();
            }
        }
        self.acts.apply(e, interactive)
    }
}

/// Headless toggle button (`role="button"`, `aria-pressed`) wrapping a caller-supplied visual [`El`].
pub struct Toggle {
    pressed: bool,
    content: El,
    label: Option<String>,
    description: Option<String>,
    disabled: bool,
    return_activates: bool,
    acts: Acts,
}

impl Toggle {
    /// Creates a headless toggle button in state `pressed` around `content`.
    pub fn new(pressed: bool, content: El) -> Self {
        Self {
            pressed,
            content,
            label: None,
            description: None,
            disabled: false,
            return_activates: true,
            acts: Acts::default(),
        }
    }

    /// Accessible name (`aria-label`).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = nonblank(label);
        self
    }

    /// Accessible description (`aria-description`).
    pub fn description(mut self, desc: impl Into<String>) -> Self {
        self.description = Some(desc.into());
        self
    }

    /// Disables the toggle and drops toggle handlers.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Whether `Enter` toggles this button while focused in addition to `Space` (default `true`).
    pub fn press_on_return(mut self, enabled: bool) -> Self {
        self.return_activates = enabled;
        self
    }

    /// Called on click, `Space`, or `Enter` when enabled.
    pub fn on_toggle<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.acts.press(f);
        self
    }

    /// [`Self::on_toggle`] with [`Tx`].
    pub fn on_toggle_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.acts.press_tx(f);
        self
    }

    /// State-independent toggle handler.
    pub fn on_toggle_tx_any(mut self, f: impl Fn(&mut Tx) + 'static) -> Self {
        self.acts.press_tx_any(f);
        self
    }

    /// Installs a pre-erased [`TxHandler`] for toggle events (dropped when disabled).
    pub fn on_toggle_handler(mut self, handler: TxHandler) -> Self {
        self.acts.press_handler(handler);
        self
    }

    /// Replaces any queued toggle handlers with those collected in `acts`.
    pub fn with_acts(mut self, acts: Acts) -> Self {
        self.acts = acts;
        self
    }

    /// Returns `content` decorated as an accessible toggle button.
    pub fn build(self) -> El {
        let mut btn = Button::new(self.content)
            .pressed(self.pressed)
            .disabled(self.disabled)
            .press_on_return(self.return_activates)
            .with_acts(self.acts);
        if let Some(label) = self.label {
            btn = btn.label(label);
        }
        if let Some(desc) = self.description {
            btn = btn.description(desc);
        }
        btn.build()
    }
}

/// Headless switch (`role="switch"`, `aria-checked`) wrapping a caller-supplied visual [`El`].
pub struct Switch {
    checked: bool,
    content: El,
    label: Option<String>,
    description: Option<String>,
    disabled: bool,
    return_activates: bool,
    acts: Acts,
}

impl Switch {
    /// Creates a headless switch in state `checked` around `content`.
    pub fn new(checked: bool, content: El) -> Self {
        Self {
            checked,
            content,
            label: None,
            description: None,
            disabled: false,
            return_activates: true,
            acts: Acts::default(),
        }
    }

    /// Accessible name (`aria-label`).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = nonblank(label);
        self
    }

    /// Accessible description (`aria-description`).
    pub fn description(mut self, desc: impl Into<String>) -> Self {
        self.description = Some(desc.into());
        self
    }

    /// Disables the switch and drops toggle handlers.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Whether `Enter` toggles this switch while focused in addition to `Space` (default `true`).
    pub fn press_on_return(mut self, enabled: bool) -> Self {
        self.return_activates = enabled;
        self
    }

    /// Called on click, `Space`, or `Enter` when enabled.
    pub fn on_toggle<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.acts.press(f);
        self
    }

    /// [`Self::on_toggle`] with [`Tx`].
    pub fn on_toggle_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.acts.press_tx(f);
        self
    }

    /// State-independent toggle handler.
    pub fn on_toggle_tx_any(mut self, f: impl Fn(&mut Tx) + 'static) -> Self {
        self.acts.press_tx_any(f);
        self
    }

    /// Installs a pre-erased [`TxHandler`] for toggle events (dropped when disabled).
    pub fn on_toggle_handler(mut self, handler: TxHandler) -> Self {
        self.acts.press_handler(handler);
        self
    }

    /// Replaces any queued toggle handlers with those collected in `acts`.
    pub fn with_acts(mut self, acts: Acts) -> Self {
        self.acts = acts;
        self
    }

    /// Returns `content` decorated with `role="switch"` and `aria-checked`.
    pub fn build(self) -> El {
        let enabled = !self.disabled;
        let mut e = self
            .content
            .role("switch")
            .checked(self.checked)
            .focusable(enabled)
            .disabled(self.disabled);
        if enabled && self.return_activates {
            e = e.press_on_return();
        }
        if let Some(label) = self.label {
            e = e.label(label);
        }
        if let Some(desc) = self.description {
            e = e.description(desc);
        }
        self.acts.apply(e, enabled)
    }
}

/// Headless checkbox (`role="checkbox"`, `aria-checked="true"|"false"|"mixed"`) wrapping a
/// caller-supplied visual [`El`].
pub struct Checkbox {
    checked: bool,
    indeterminate: bool,
    content: El,
    label: Option<String>,
    description: Option<String>,
    disabled: bool,
    acts: Acts,
}

impl Checkbox {
    /// Creates a headless checkbox in state `checked` around `content`.
    pub fn new(checked: bool, content: El) -> Self {
        Self {
            checked,
            indeterminate: false,
            content,
            label: None,
            description: None,
            disabled: false,
            acts: Acts::default(),
        }
    }

    /// Sets the mixed / indeterminate state (`aria-checked="mixed"`, taking precedence over
    /// `checked`).
    pub fn indeterminate(mut self, indeterminate: bool) -> Self {
        self.indeterminate = indeterminate;
        self
    }

    /// Accessible name (`aria-label`).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = nonblank(label);
        self
    }

    /// Accessible description (`aria-description`).
    pub fn description(mut self, desc: impl Into<String>) -> Self {
        self.description = Some(desc.into());
        self
    }

    /// Disables the checkbox and drops toggle handlers.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Called on click or `Space` when enabled.
    pub fn on_toggle<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.acts.press(f);
        self
    }

    /// [`Self::on_toggle`] with [`Tx`].
    pub fn on_toggle_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.acts.press_tx(f);
        self
    }

    /// State-independent toggle handler.
    pub fn on_toggle_tx_any(mut self, f: impl Fn(&mut Tx) + 'static) -> Self {
        self.acts.press_tx_any(f);
        self
    }

    /// Installs a pre-erased [`TxHandler`] for toggle events (dropped when disabled).
    pub fn on_toggle_handler(mut self, handler: TxHandler) -> Self {
        self.acts.press_handler(handler);
        self
    }

    /// Replaces any queued toggle handlers with those collected in `acts`.
    pub fn with_acts(mut self, acts: Acts) -> Self {
        self.acts = acts;
        self
    }

    /// Returns `content` decorated with `role="checkbox"` and its checked/mixed state.
    pub fn build(self) -> El {
        let enabled = !self.disabled;
        let mut e = self.content.role("checkbox").focusable(enabled).disabled(self.disabled);
        e = if self.indeterminate { e.checked_mixed() } else { e.checked(self.checked) };
        if let Some(label) = self.label {
            e = e.label(label);
        }
        if let Some(desc) = self.description {
            e = e.description(desc);
        }
        self.acts.apply(e, enabled)
    }
}
