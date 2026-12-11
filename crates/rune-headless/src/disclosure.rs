//! Disclosure open/close state machine and headless [`Disclosure`] builder.

use rune::machine::Effects;
use rune::{El, Tx, TxHandler, col};

use crate::Acts;

/// Phase of a [`DisclosureState`] machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DisclosurePhase {
    #[default]
    Closed,
    Open,
}

/// Events accepted by [`DisclosureState::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DisclosureEvent {
    /// Open the disclosure if closed.
    Open,
    /// Close the disclosure if open and return focus to its trigger.
    Close,
    /// Flip between closed and open.
    Toggle,
    /// Dismiss via `Escape` (closes and requests focus return to the trigger).
    Escape,
    /// Dismiss via an outside pointer press (closes without stealing focus back to the trigger).
    OutsidePress,
}

/// Side effects emitted by [`DisclosureState::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DisclosureEffect {
    /// Move focus into the newly opened content region.
    FocusContent,
    /// Return focus to the disclosure trigger.
    FocusTrigger,
}

/// Explicit state machine for open/close disclosures, collapsibles, accordions, and popovers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct DisclosureState {
    phase: DisclosurePhase,
}

impl DisclosureState {
    /// Creates a disclosure state starting in `open`.
    pub const fn new(open: bool) -> Self {
        Self { phase: if open { DisclosurePhase::Open } else { DisclosurePhase::Closed } }
    }

    /// Returns whether the disclosure is currently open.
    pub const fn is_open(&self) -> bool {
        matches!(self.phase, DisclosurePhase::Open)
    }

    /// Returns the current [`DisclosurePhase`].
    pub const fn phase(&self) -> DisclosurePhase {
        self.phase
    }

    /// Transitions via [`DisclosureEvent::Open`].
    pub fn open(&mut self) -> Effects<DisclosureEffect> {
        self.step(DisclosureEvent::Open)
    }

    /// Transitions via [`DisclosureEvent::Close`].
    pub fn close(&mut self) -> Effects<DisclosureEffect> {
        self.step(DisclosureEvent::Close)
    }

    /// Transitions via [`DisclosureEvent::Toggle`].
    pub fn toggle(&mut self) -> Effects<DisclosureEffect> {
        self.step(DisclosureEvent::Toggle)
    }

    /// Advances the disclosure state machine and returns any focus side effects.
    pub fn step(&mut self, event: DisclosureEvent) -> Effects<DisclosureEffect> {
        match (self.phase, event) {
            (DisclosurePhase::Closed, DisclosureEvent::Open | DisclosureEvent::Toggle) => {
                self.phase = DisclosurePhase::Open;
                Effects::one(DisclosureEffect::FocusContent)
            }
            (DisclosurePhase::Open, DisclosureEvent::Close | DisclosureEvent::Toggle | DisclosureEvent::Escape) => {
                self.phase = DisclosurePhase::Closed;
                Effects::one(DisclosureEffect::FocusTrigger)
            }
            (DisclosurePhase::Open, DisclosureEvent::OutsidePress) => {
                self.phase = DisclosurePhase::Closed;
                Effects::none()
            }
            _ => Effects::none(),
        }
    }
}

/// Headless disclosure builder: wires ARIA `button` + `aria-expanded` + `aria-controls` +
/// keyboard/pointer toggle onto a caller-supplied trigger [`El`], and `region` + `aria-labelledby`
/// onto a caller-supplied content [`El`] without adding visual chrome.
pub struct Disclosure {
    key: String,
    trigger_key: Option<String>,
    content_key: Option<String>,
    open: bool,
    disabled: bool,
    label: Option<String>,
    trigger: Option<El>,
    content: Option<El>,
    acts: Acts,
}

impl Disclosure {
    /// Creates a headless disclosure keyed `key` in state `open`.
    #[inline]
    pub fn new(key: impl Into<String>, open: bool) -> Self {
        Self::new_inner(key.into(), open)
    }

    fn new_inner(key: String, open: bool) -> Self {
        Self {
            key,
            trigger_key: None,
            content_key: None,
            open,
            disabled: false,
            label: None,
            trigger: None,
            content: None,
            acts: Acts::default(),
        }
    }

    /// Updates whether the disclosure is open.
    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    /// Overrides the trigger element's key (defaults to `"{key}-trigger"`; blank restores default).
    pub fn trigger_key(mut self, key: impl Into<String>) -> Self {
        self.trigger_key = crate::nonblank(key);
        self
    }

    /// Overrides the content region's key (defaults to `"{key}-content"`; blank restores default).
    pub fn content_key(mut self, key: impl Into<String>) -> Self {
        self.content_key = crate::nonblank(key);
        self
    }

    /// Supplies the custom visual trigger element.
    pub fn trigger(mut self, trigger: El) -> Self {
        self.trigger = Some(trigger);
        self
    }

    /// Supplies the custom visual trigger element using a render closure receiving `open`.
    pub fn trigger_with(mut self, render: impl FnOnce(bool) -> El) -> Self {
        self.trigger = Some(render(self.open));
        self
    }

    /// Supplies the custom content element shown while `open` is true.
    pub fn content(mut self, content: El) -> Self {
        self.content = Some(content);
        self
    }

    /// Supplies the custom content element lazily, invoking `render` only when `open` is true.
    pub fn content_with(mut self, render: impl FnOnce() -> El) -> Self {
        if self.open {
            self.content = Some(render());
        }
        self
    }

    /// Sets the accessible label on the trigger (and fallback region label).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = crate::nonblank(label);
        self
    }

    /// Disables the disclosure trigger and suppresses toggle callbacks.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Callback invoked on trigger click, `Space`, or `Enter` when enabled.
    pub fn on_toggle<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.acts.press(f);
        self
    }

    /// [`Self::on_toggle`] with [`Tx`].
    pub fn on_toggle_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.acts.press_tx(f);
        self
    }

    /// State-independent toggle callback.
    pub fn on_toggle_tx_any(mut self, f: impl Fn(&mut Tx) + 'static) -> Self {
        self.acts.press_tx_any(f);
        self
    }

    /// Installs a pre-erased [`TxHandler`] invoked on toggle when enabled (dropped when disabled).
    pub fn on_toggle_handler(mut self, handler: TxHandler) -> Self {
        self.acts.press_handler(handler);
        self
    }

    /// Builds the trigger and optional open content separately so the caller controls layout.
    pub fn build_parts(self) -> (El, Option<El>) {
        let trigger_key = self.trigger_key.unwrap_or_else(|| [self.key.as_str(), "-trigger"].concat());
        let content_key = self.content_key.unwrap_or_else(|| [self.key.as_str(), "-content"].concat());
        let enabled = !self.disabled;

        let mut trigger = self
            .trigger
            .unwrap_or_else(rune::el)
            .key(trigger_key.clone())
            .role("button")
            .expanded(self.open)
            .focusable(enabled)
            .disabled(self.disabled);
        if enabled {
            trigger = trigger.press_on_return();
        }
        if self.open {
            trigger = trigger.controls(content_key.clone());
        }
        if let Some(ref label) = self.label {
            trigger = trigger.label(label.clone());
        }
        let trigger = self.acts.apply(trigger, enabled);

        let content = if self.open {
            let mut region = self
                .content
                .unwrap_or_else(rune::el)
                .key(content_key)
                .role("region")
                .labelled_by(trigger_key);
            if let Some(label) = self.label {
                region = region.label(label);
            }
            Some(region)
        } else {
            None
        };
        (trigger, content)
    }

    /// Builds an unstyled column stacking the trigger and, when open, the content region.
    pub fn build(self) -> El {
        let key = self.key.clone();
        let (trigger, content) = self.build_parts();
        let mut root = col().key(key).role("group").child(trigger);
        if let Some(c) = content {
            root = root.child(c);
        }
        root
    }
}
