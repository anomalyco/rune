//! Reusable copy-to-clipboard button with a transient copied confirmation state.
//!
//! Renders an [`IconButton`] by default (square icon-only trigger using `k.glyph.copy` at rest
//! and `k.glyph.check` while copied), or a labeled [`Button`] when [`CopyButton::show_label`] is
//! enabled. Pressing the enabled button writes its text payload via [`Tx::copy`], optionally
//! announces the confirmation label via [`Tx::announce`], and advances any bound
//! [`CopyButtonState`] using the app clock ([`Tx::clock`]) and [`Tx::wake_at`] with zero
//! wall-clock calls.

use std::rc::Rc;

use rune::machine::{Attempt, Effects, Seq};
use rune::{Color, El, Icon, LiveRegion, StateAccess, Tx, TxHandler, icon};

use crate::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, State, nonblank,
};

const DEFAULT_COPIED_LABEL: &str = "Copied";

type CopyLens = Rc<dyn for<'a> Fn(StateAccess<'a>) -> Option<&'a mut CopyButtonState>>;

/// Explicit confirmation phase of a [`CopyButtonState`] machine.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum CopyButtonPhase {
    /// Resting state showing the copy glyph / label.
    #[default]
    Idle,
    /// Transient confirmation state showing the check glyph / copied label until `due` seconds on
    /// the app clock ([`Tx::clock`]).
    Copied { attempt: Attempt, due: f64 },
}

/// Input events accepted by [`CopyButtonState::step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CopyButtonEvent {
    /// Enter (or restart) the transient copied phase at app clock `now` for `duration` seconds.
    /// Non-finite or non-positive durations return to [`CopyButtonPhase::Idle`] without a timer.
    Copied { now: f64, duration: f64 },
    /// Advance the logical clock to `now`, reverting to [`CopyButtonPhase::Idle`] once
    /// `now >= due`. Non-finite `now` values are ignored.
    Tick { now: f64 },
    /// Timer callback for a specific [`Attempt`]; stale attempts are ignored.
    Timeout { attempt: Attempt },
    /// Immediately return to [`CopyButtonPhase::Idle`].
    Reset,
}

/// Side effects emitted by [`CopyButtonState::step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CopyButtonEffect {
    /// Schedule a timer wake at `due` seconds on the app clock (`tx.wake_at(due)`).
    WakeAt { attempt: Attempt, due: f64 },
}

/// Deterministic state machine tracking a [`CopyButton`]'s transient copied confirmation window.
///
/// Store one per copy button in your app state, pass it to [`CopyButton::bind`], and call
/// [`CopyButtonState::poll`] inside your window's `poll` hook (returning `true` when it returns
/// `true` so the view rebuilds back to the idle state).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CopyButtonState {
    seq: Seq,
    phase: CopyButtonPhase,
}

impl CopyButtonState {
    /// Creates a state machine starting in [`CopyButtonPhase::Idle`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the current phase.
    #[inline]
    pub const fn phase(&self) -> CopyButtonPhase {
        self.phase
    }

    /// Returns `true` while the transient copied confirmation is active.
    #[inline]
    pub const fn is_copied(&self) -> bool {
        matches!(self.phase, CopyButtonPhase::Copied { .. })
    }

    /// Returns the active confirmation timer's `(attempt, due)` when copied.
    #[inline]
    pub const fn due(&self) -> Option<(Attempt, f64)> {
        match self.phase {
            CopyButtonPhase::Idle => None,
            CopyButtonPhase::Copied { attempt, due } => Some((attempt, due)),
        }
    }

    /// Applies one [`CopyButtonEvent`] and returns any timer effect to schedule.
    pub fn step(&mut self, event: CopyButtonEvent) -> Effects<CopyButtonEffect> {
        match event {
            CopyButtonEvent::Copied { now, duration } => {
                if !now.is_finite() || !duration.is_finite() || duration <= 0.0 {
                    self.phase = CopyButtonPhase::Idle;
                    return Effects::none();
                }
                let due = now + duration;
                if !due.is_finite() {
                    self.phase = CopyButtonPhase::Idle;
                    return Effects::none();
                }
                let attempt = self.seq.next();
                self.phase = CopyButtonPhase::Copied { attempt, due };
                Effects::one(CopyButtonEffect::WakeAt { attempt, due })
            }
            CopyButtonEvent::Tick { now } => {
                if now.is_finite()
                    && let CopyButtonPhase::Copied { due, .. } = self.phase
                    && now >= due
                {
                    self.phase = CopyButtonPhase::Idle;
                }
                Effects::none()
            }
            CopyButtonEvent::Timeout { attempt } => {
                if let CopyButtonPhase::Copied { attempt: active, .. } = self.phase
                    && active == attempt
                {
                    self.phase = CopyButtonPhase::Idle;
                }
                Effects::none()
            }
            CopyButtonEvent::Reset => {
                self.phase = CopyButtonPhase::Idle;
                Effects::none()
            }
        }
    }

    /// Starts (or extends) the copied confirmation window at `now` for `duration` seconds.
    pub fn trigger(&mut self, now: f64, duration: f64) -> Effects<CopyButtonEffect> {
        self.step(CopyButtonEvent::Copied { now, duration })
    }

    /// Starts (or extends) the copied confirmation window on `tx.clock()` and schedules
    /// [`Tx::wake_at`] for any emitted wake deadline.
    pub fn trigger_tx(&mut self, duration: f64, tx: &mut Tx) {
        for effect in self.trigger(tx.clock(), duration) {
            match effect {
                CopyButtonEffect::WakeAt { due, .. } => tx.wake_at(due),
            }
        }
    }

    /// Reverts to [`CopyButtonPhase::Idle`] once `now >= due`, returning `true` when the visible
    /// copied state changed.
    pub fn poll(&mut self, now: f64) -> bool {
        let was = self.is_copied();
        let effects = self.step(CopyButtonEvent::Tick { now });
        debug_assert!(effects.is_empty());
        was != self.is_copied()
    }

    /// Immediately resets to [`CopyButtonPhase::Idle`], returning `true` when the button was in
    /// the copied state.
    pub fn reset(&mut self) -> bool {
        let was = self.is_copied();
        let effects = self.step(CopyButtonEvent::Reset);
        debug_assert!(effects.is_empty());
        was != self.is_copied()
    }
}

/// Reusable copy-to-clipboard button with transient confirmation feedback.
///
/// ```
/// # extern crate rune_kit_core as rune_kit;
/// use rune_kit::{CopyButton, CopyButtonState, Kit};
///
/// struct App { copy: CopyButtonState }
///
/// let k = Kit::neutral(true);
/// let state = CopyButtonState::new();
/// let _icon_btn = CopyButton::new("192.0.2.1")
///     .bind(&state, |s: &mut App| &mut s.copy)
///     .build(&k);
/// let _text_btn = CopyButton::new("192.0.2.1")
///     .show_label(true)
///     .label("Copy address")
///     .copied_label("Copied address")
///     .copied(state.is_copied())
///     .build(&k);
/// ```
pub struct CopyButton {
    value: String,
    label: Option<String>,
    copied_label: Option<String>,
    show_label: bool,
    icon: Option<&'static Icon>,
    copied_icon: Option<&'static Icon>,
    copied_color: Option<Color>,
    variant: ButtonVariant,
    icon_variant: IconButtonVariant,
    size: ControlSize,
    state: State,
    copied: bool,
    duration: f64,
    help: Option<String>,
    copied_help: Option<String>,
    shortcut: Option<String>,
    announce: bool,
    lens: Option<CopyLens>,
    on_copy: Option<TxHandler>,
}

impl CopyButton {
    /// Default confirmation duration in seconds (`2.0` s).
    pub const DEFAULT_DURATION: f64 = 2.0;

    /// Creates an icon-only copy button that copies `value` to the clipboard when activated.
    #[inline]
    pub fn new(value: impl Into<String>) -> Self {
        Self::new_inner(value.into())
    }

    fn new_inner(value: String) -> Self {
        Self {
            value,
            label: None,
            copied_label: None,
            show_label: false,
            icon: None,
            copied_icon: None,
            copied_color: None,
            variant: ButtonVariant::Neutral,
            icon_variant: IconButtonVariant::GhostMuted,
            size: ControlSize::Regular,
            state: State::Rest,
            copied: false,
            duration: Self::DEFAULT_DURATION,
            help: None,
            copied_help: None,
            shortcut: None,
            announce: true,
            lens: None,
            on_copy: None,
        }
    }

    /// Shows the resting/copied text label beside the glyph (`false` by default for an icon-only
    /// [`IconButton`]; `true` builds a labeled [`Button`]).
    pub fn show_label(mut self, show: bool) -> Self {
        self.show_label = show;
        self
    }

    /// Overrides the resting label (default: `rune::labels::label(rune::Label::Copy)`). Used as
    /// the accessible name in icon-only mode and the visible text when [`Self::show_label`] is
    /// `true`. Blank values are ignored.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = nonblank(label);
        self
    }

    /// Overrides the transient copied confirmation label (default: `"Copied"`). Blank values are
    /// ignored.
    pub fn copied_label(mut self, label: impl Into<String>) -> Self {
        self.copied_label = nonblank(label);
        self
    }

    /// Overrides the resting glyph (`k.glyph.copy` by default).
    pub fn icon(mut self, glyph: &'static Icon) -> Self {
        self.icon = Some(glyph);
        self
    }

    /// Overrides the transient copied confirmation glyph (`k.glyph.check` by default).
    pub fn copied_icon(mut self, glyph: &'static Icon) -> Self {
        self.copied_icon = Some(glyph);
        self
    }

    /// Overrides the copied confirmation glyph tint (`k.c.success.icon` by default).
    pub fn copied_color(mut self, color: Color) -> Self {
        self.copied_color = Some(color);
        self
    }

    /// Surface variant when [`Self::show_label`] is `true` ([`ButtonVariant::Neutral`] by
    /// default).
    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    /// Surface variant when icon-only ([`IconButtonVariant::GhostMuted`] by default).
    pub fn icon_variant(mut self, variant: IconButtonVariant) -> Self {
        self.icon_variant = variant;
        self
    }

    /// Control size ([`ControlSize::Regular`] by default; follows [`Kit::with_text_scale`]).
    pub fn control_size(mut self, size: ControlSize) -> Self {
        self.size = size;
        self
    }

    crate::controls::state_setters!();

    /// Sets the controlled copied confirmation state directly (overriding any prior
    /// [`Self::bind`] snapshot for stories or custom state).
    pub fn copied(mut self, copied: bool) -> Self {
        self.copied = copied;
        self
    }

    /// How long (in seconds on [`Tx::clock`]) a bound [`CopyButtonState`] stays in the copied
    /// state after a press (`2.0` s by default). Non-finite values are ignored; negative values
    /// clamp to `0.0` (which copies without entering the copied phase).
    pub fn duration(mut self, seconds: f64) -> Self {
        if seconds.is_finite() {
            self.duration = seconds.max(0.0);
        }
        self
    }

    /// Tooltip text while resting (`El::help` and accessible description).
    pub fn help(mut self, text: impl Into<String>) -> Self {
        self.help = nonblank(text);
        self
    }

    /// Tooltip text while in the copied confirmation state (falls back to [`Self::help`] when
    /// unset).
    pub fn copied_help(mut self, text: impl Into<String>) -> Self {
        self.copied_help = nonblank(text);
        self
    }

    /// Shortcut hint appended to the button's tooltip and accessibility metadata.
    pub fn shortcut(mut self, shortcut: impl Into<String>) -> Self {
        self.shortcut = nonblank(shortcut);
        self
    }

    /// Whether pressing the button politely announces the copied label to assistive technology
    /// via [`Tx::announce`] (`true` by default).
    pub fn announce(mut self, announce: bool) -> Self {
        self.announce = announce;
        self
    }

    /// Binds this button to an app-owned [`CopyButtonState`]. Reads `state.is_copied()` for the
    /// current build and triggers [`CopyButtonState::trigger_tx`] on press.
    pub fn bind<S: 'static>(
        mut self,
        state: &CopyButtonState,
        access: impl for<'a> Fn(&'a mut S) -> &'a mut CopyButtonState + 'static,
    ) -> Self {
        self.copied = state.is_copied();
        self.lens = Some(Rc::new(move |s: StateAccess<'_>| s.cast::<S>().map(&access)));
        self
    }

    /// Optional callback invoked after copying the text payload to the clipboard.
    pub fn on_copy<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_copy = Some(TxHandler::new(f));
        self
    }

    /// State-independent variant of [`Self::on_copy`].
    pub fn on_copy_any(mut self, f: impl Fn(&mut Tx) + 'static) -> Self {
        self.on_copy = Some(TxHandler::any(f));
        self
    }

    /// Builds the configured button element using `k`'s tokens and active text scale.
    pub fn build(self, k: &Kit) -> El {
        let (active_label, announce_label) = if self.copied {
            let copied = self.copied_label.unwrap_or_else(|| DEFAULT_COPIED_LABEL.to_owned());
            let ann = self.announce.then(|| copied.clone());
            (copied, ann)
        } else {
            let rest = self.label.unwrap_or_else(|| rune::labels::label(rune::Label::Copy));
            let ann = self.announce.then(|| self.copied_label.unwrap_or_else(|| DEFAULT_COPIED_LABEL.to_owned()));
            (rest, ann)
        };
        let active_help = if self.copied { self.copied_help.or(self.help) } else { self.help };

        let rest_glyph = self.icon.unwrap_or(k.glyph.copy);
        let copied_glyph = self.copied_icon.unwrap_or(k.glyph.check);
        let copied_tint = self.copied_color.unwrap_or(k.c.success.icon);

        let payload = self.value;
        let duration = self.duration;
        let lens = self.lens;
        let on_copy = self.on_copy;
        let press = TxHandler::from_erased(move |mut state: StateAccess<'_>, tx: &mut Tx| {
            tx.copy(payload.clone());
            if let Some(lens) = &lens
                && let Some(copy_state) = lens(state.reborrow())
            {
                copy_state.trigger_tx(duration, tx);
            }
            if let Some(lbl) = &announce_label {
                tx.announce(lbl.clone(), LiveRegion::Polite);
            }
            if let Some(cb) = &on_copy {
                cb.call(state, tx);
            }
        });

        if self.show_label {
            let mut btn = Button::new(active_label)
                .variant(self.variant)
                .control_size(self.size)
                .state(self.state)
                .on_press(press);
            if self.copied {
                let icon_size = k.button_metrics(self.size).icon;
                btn = btn.leading(icon(copied_glyph, icon_size).key("icon").color(copied_tint));
            } else {
                btn = btn.icon(rest_glyph);
            }
            if let Some(help) = active_help {
                btn = btn.help(help);
            }
            if let Some(sc) = self.shortcut {
                btn = btn.shortcut(sc);
            }
            btn.build(k)
        } else {
            let mut btn = if self.copied {
                let glyph_size = k.icon_button_metrics(self.size).icon;
                IconButton::from_el(icon(copied_glyph, glyph_size).key("icon").color(copied_tint))
            } else {
                IconButton::new(rest_glyph)
            }
            .variant(self.icon_variant)
            .control_size(self.size)
            .state(self.state)
            .label(active_label)
            .on_press(press);
            if let Some(help) = active_help {
                btn = btn.help(help);
            }
            if let Some(sc) = self.shortcut {
                btn = btn.shortcut(sc);
            }
            btn.build(k)
        }
    }
}

#[cfg(test)]
#[path = "copy_button_tests.rs"]
mod tests;
