//! Reusable copy-to-clipboard button with a transient copied confirmation state.
//!
//! Renders an [`IconButton`] by default (square icon-only trigger using `k.glyph.copy` at rest
//! and `k.glyph.check` while copied), or a labeled [`Button`] when [`CopyButton::show_label`] is
//! enabled. Construct with [`CopyButton::new`] for an eager text payload, [`CopyButton::lazy`] /
//! [`CopyButton::lazy_any`] to compute or guard the payload on press, or [`CopyButton::deferred`]
//! / [`CopyButton::on_press_tx`] for caller-owned and async clipboard flows where confirmation
//! triggers explicitly via [`CopyButtonState::trigger_tx`]. Bound [`CopyButtonState`] timers run
//! on the app clock ([`Tx::clock`]) and [`Tx::wake_at`] with zero wall-clock calls.

use std::rc::Rc;

use rune::machine::{Attempt, Effects, Seq};
use rune::{Color, El, Icon, LiveRegion, StateAccess, Tx, TxHandler, icon};

use crate::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, State, nonblank,
};

const DEFAULT_COPIED_LABEL: &str = "Copied";

type CopyLens = Rc<dyn for<'a> Fn(StateAccess<'a>) -> Option<&'a mut CopyButtonState>>;
type CopyProvider = Rc<dyn Fn(StateAccess<'_>) -> Option<String>>;

enum CopySource {
    Eager(String),
    Lazy(CopyProvider),
    Deferred,
}

fn complete_copy(
    payload: String,
    duration: f64,
    lens: &Option<CopyLens>,
    announce_label: &Option<String>,
    on_copy: &Option<TxHandler>,
    mut state: StateAccess<'_>,
    tx: &mut Tx,
) {
    tx.copy(payload);
    if let Some(lens) = lens
        && let Some(copy_state) = lens(state.reborrow())
    {
        copy_state.trigger_tx(duration, tx);
    }
    if let Some(lbl) = announce_label {
        tx.announce(lbl.clone(), LiveRegion::Polite);
    }
    if let Some(cb) = on_copy {
        cb.call(state, tx);
    }
}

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
    source: CopySource,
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
        Self::from_source(CopySource::Eager(value.into()))
    }

    /// Creates an icon-only copy button whose clipboard payload is computed on demand only when
    /// activated.
    ///
    /// `provider` is never invoked during view construction. When pressed, returning `Some(text)`
    /// writes `text` via [`Tx::copy`], triggers any bound [`CopyButtonState`], politely announces
    /// the confirmation label when [`Self::announce`] is enabled, and invokes any [`Self::on_copy`]
    /// callback. Returning `None` skips all of those steps and leaves any bound state unchanged.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::{CopyButton, CopyButtonState, Kit};
    ///
    /// struct App { allowed: bool, body: String, copy: CopyButtonState }
    ///
    /// let k = Kit::neutral(true);
    /// let state = CopyButtonState::new();
    /// let _btn = CopyButton::lazy(|s: &mut App| s.allowed.then(|| s.body.clone()))
    ///     .bind(&state, |s: &mut App| &mut s.copy)
    ///     .build(&k);
    /// ```
    #[inline]
    pub fn lazy<S: 'static>(provider: impl Fn(&mut S) -> Option<String> + 'static) -> Self {
        let provider: CopyProvider = Rc::new(move |s: StateAccess<'_>| s.cast::<S>().and_then(&provider));
        Self::from_source(CopySource::Lazy(provider))
    }

    /// State-independent variant of [`Self::lazy`].
    #[inline]
    pub fn lazy_any(provider: impl Fn() -> Option<String> + 'static) -> Self {
        let provider: CopyProvider = Rc::new(move |_: StateAccess<'_>| provider());
        Self::from_source(CopySource::Lazy(provider))
    }

    /// Creates an icon-only copy button whose clipboard write, confirmation transition, and
    /// assistive announcement are owned by the caller's press callback.
    ///
    /// Pressing a deferred button runs only the callback attached via [`Self::on_copy`],
    /// [`Self::on_copy_any`], or [`Self::on_copy_handler`] (or [`Self::on_press_tx`]) without
    /// writing to the clipboard, triggering any bound [`CopyButtonState`], or announcing. Use this
    /// for scope-guarded copies, rich/image/secret clipboard writes, or async flows such as
    /// [`Tx::copy_then`] where the caller triggers [`CopyButtonState::trigger_tx`] once the write
    /// succeeds.
    #[inline]
    pub fn deferred() -> Self {
        Self::from_source(CopySource::Deferred)
    }

    /// Shorthand for [`Self::deferred`] paired with a typed press callback that owns the clipboard
    /// write and any explicit [`CopyButtonState::trigger_tx`] confirmation.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune::LiveRegion;
    /// use rune_kit::{CopyButton, CopyButtonState, Kit};
    ///
    /// struct App { payload: String, copy: CopyButtonState }
    ///
    /// let k = Kit::neutral(true);
    /// let state = CopyButtonState::new();
    /// let _btn = CopyButton::on_press_tx(|s: &mut App, tx| {
    ///     tx.copy_then(s.payload.clone(), |s: &mut App, res, tx| {
    ///         if res.is_ok() {
    ///             s.copy.trigger_tx(CopyButton::DEFAULT_DURATION, tx);
    ///             tx.announce("Copied", LiveRegion::Polite);
    ///         }
    ///     });
    /// })
    /// .copied(state.is_copied())
    /// .build(&k);
    /// ```
    #[inline]
    pub fn on_press_tx<S: 'static>(f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        Self::deferred().on_copy(f)
    }

    fn from_source(source: CopySource) -> Self {
        Self {
            source,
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
    /// current build; for [`Self::new`] and [`Self::lazy`] (when `Some` is returned), pressing also
    /// triggers [`CopyButtonState::trigger_tx`]. For [`Self::deferred`] / [`Self::on_press_tx`],
    /// confirmation remains caller-controlled via [`CopyButtonState::trigger_tx`].
    pub fn bind<S: 'static>(
        mut self,
        state: &CopyButtonState,
        access: impl for<'a> Fn(&'a mut S) -> &'a mut CopyButtonState + 'static,
    ) -> Self {
        self.copied = state.is_copied();
        self.lens = Some(Rc::new(move |s: StateAccess<'_>| s.cast::<S>().map(&access)));
        self
    }

    /// Optional callback invoked after copying the text payload in [`Self::new`] / [`Self::lazy`]
    /// mode, or as the sole press handler in [`Self::deferred`] mode.
    pub fn on_copy<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_copy = Some(TxHandler::new(f));
        self
    }

    /// State-independent variant of [`Self::on_copy`].
    pub fn on_copy_any(mut self, f: impl Fn(&mut Tx) + 'static) -> Self {
        self.on_copy = Some(TxHandler::any(f));
        self
    }

    /// Type-erased [`TxHandler`] variant of [`Self::on_copy`].
    pub fn on_copy_handler(mut self, handler: TxHandler) -> Self {
        self.on_copy = Some(handler);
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

        let duration = self.duration;
        let lens = self.lens;
        let on_copy = self.on_copy;
        let press = match self.source {
            CopySource::Eager(payload) => Some(TxHandler::from_erased(
                move |state: StateAccess<'_>, tx: &mut Tx| {
                    complete_copy(payload.clone(), duration, &lens, &announce_label, &on_copy, state, tx);
                },
            )),
            CopySource::Lazy(provider) => Some(TxHandler::from_erased(
                move |mut state: StateAccess<'_>, tx: &mut Tx| {
                    if let Some(payload) = provider(state.reborrow()) {
                        complete_copy(payload, duration, &lens, &announce_label, &on_copy, state, tx);
                    }
                },
            )),
            CopySource::Deferred => on_copy,
        };

        if self.show_label {
            let mut btn = Button::new(active_label)
                .variant(self.variant)
                .control_size(self.size)
                .state(self.state);
            if let Some(press) = press {
                btn = btn.on_press(press);
            }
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
            .label(active_label);
            if let Some(press) = press {
                btn = btn.on_press(press);
            }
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
