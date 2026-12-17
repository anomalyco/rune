//! Headless physical shortcut recorder state machine ([`ShortcutRecorderState`]), default error
//! wording ([`shortcut_error_message`]), and WAI-ARIA / input builder ([`ShortcutRecorder`]).
//!
//! Carries zero visual chrome: callers supply any [`El`] presentation while reusing the exact
//! capture machine (held-modifier previews, key-repeat & release swallowing, Escape cancel,
//! Backspace clear, modifier requirement check, refusal retention until a new chord starts, and
//! focus-loss cancellation even while disabled).

use std::marker::PhantomData;
use std::rc::Rc;

use rune::{El, Mods, PhysicalInput, PhysicalInputHandler, PhysicalKeyCode, Shortcut, ShortcutError, Tx, TxHandler};

use crate::{Lens, OptionalLens, ShortcutChangeHandler, ShortcutValidateHandler, pin_opt_lens};

/// Default accessible placeholder / value when idle with no shortcut recorded.
pub const DEFAULT_PLACEHOLDER: &str = "Record shortcut";
/// Default accessible placeholder / value while actively capturing a shortcut.
pub const DEFAULT_RECORDING_PLACEHOLDER: &str = "Press shortcut";
/// Default accessible description announced while actively capturing a shortcut.
pub const DEFAULT_RECORDING_DESCRIPTION: &str = "Press a shortcut. Escape cancels; Backspace clears.";

/// A recorder's value and its capture, as one explicit machine (Desktop's keybind capture,
/// `app/src/settings/keybinds/machine.ts`: idle or capturing). Only a capture has an error, and
/// only an error has the chord it refused.
#[derive(Clone, Debug, Default)]
pub struct ShortcutRecorderState {
    shortcut: Option<Shortcut>,
    phase: Recording,
    /// The modifiers held now, which a capture shows as it waits for a key.
    held: Mods,
    unregistered: bool,
}

#[derive(Clone, Debug, Default)]
enum Recording {
    #[default]
    Idle,
    /// Waiting for a chord; `refusal` is the last one refused, until a new chord starts, and
    /// `finishing` is the key that ended or refused it, whose repeats and release are swallowed.
    Capturing { refusal: Option<Refusal>, finishing: Option<PhysicalKeyCode> },
    /// The capture is over, and the key that ended it still swallows its repeats and release.
    Swallowing { key: PhysicalKeyCode },
}

impl Recording {
    fn finishing(&self) -> Option<PhysicalKeyCode> {
        match self {
            Recording::Capturing { finishing, .. } => *finishing,
            Recording::Swallowing { key } => Some(*key),
            Recording::Idle => None,
        }
    }

    fn finishing_mut(&mut self) -> Option<&mut Option<PhysicalKeyCode>> {
        match self {
            Recording::Capturing { finishing, .. } => Some(finishing),
            Recording::Idle | Recording::Swallowing { .. } => None,
        }
    }

    fn refusal_mut(&mut self) -> Option<&mut Option<Refusal>> {
        match self {
            Recording::Capturing { refusal, .. } => Some(refusal),
            Recording::Idle | Recording::Swallowing { .. } => None,
        }
    }
}

/// Why a proposed shortcut change was rejected during capture.
///
/// Separates OS/key registration failures ([`ShortcutError`]) from application-specific policy
/// refusal copy (such as reserved app shortcuts or custom modifier requirements) without altering
/// [`rune::ShortcutError`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShortcutRejection {
    /// A registration or key-mapping error from [`rune::ShortcutError`].
    Error(ShortcutError),
    /// A human-facing policy refusal message supplied by the application.
    Message(String),
}

impl From<ShortcutError> for ShortcutRejection {
    fn from(error: ShortcutError) -> Self {
        Self::Error(error)
    }
}

/// Why a chord was refused, and the chord (`None` for a refused clear or a key that can't be one).
#[derive(Clone, Debug)]
struct Refusal {
    rejection: ShortcutRejection,
    chord: Option<Shortcut>,
}

/// Result of feeding one [`PhysicalInput`] into [`ShortcutRecorderState::step_physical`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShortcutStep {
    /// Event was not relevant to this recorder (let it propagate).
    Pass,
    /// Event was handled internally (swallowed repeat/release, modifier preview, cancel,
    /// unchanged chord, or local modifier refusal).
    Consumed,
    /// A new shortcut (`Some`) or clear (`None`) should be validated/registered by the caller,
    /// who must pass the outcome back to [`ShortcutRecorderState::finish_change`] or
    /// [`ShortcutRecorderState::finish_validation`].
    Propose(Option<Shortcut>),
}

enum Outcome {
    Pass,
    Consumed,
    Change(Option<Shortcut>),
}

impl ShortcutRecorderState {
    /// Creates a new recorder state initialized to `shortcut`.
    pub fn new(shortcut: Option<Shortcut>) -> Self {
        Self { shortcut, ..Self::default() }
    }

    /// Returns the currently committed shortcut, if any.
    pub fn shortcut(&self) -> Option<&Shortcut> {
        self.shortcut.as_ref()
    }

    /// Returns `true` while the recorder is actively waiting for a chord.
    pub fn is_recording(&self) -> bool {
        matches!(self.phase, Recording::Capturing { .. })
    }

    /// Returns the modifiers currently held during capture.
    pub fn held_modifiers(&self) -> Mods {
        self.held
    }

    fn refusal(&self) -> Option<&Refusal> {
        match &self.phase {
            Recording::Capturing { refusal, .. } => refusal.as_ref(),
            Recording::Idle | Recording::Swallowing { .. } => None,
        }
    }

    /// Returns the [`ShortcutError`] from the most recently refused chord in the active capture.
    ///
    /// Returns `None` when no refusal is active or when the refusal was a custom
    /// [`ShortcutRejection::Message`] (use [`Self::rejection`] to observe both variants).
    pub fn error(&self) -> Option<&ShortcutError> {
        match self.rejection()? {
            ShortcutRejection::Error(error) => Some(error),
            ShortcutRejection::Message(_) => None,
        }
    }

    /// Returns the rejection (either a [`ShortcutError`] or a custom policy message) from the most
    /// recently refused chord in the active capture.
    pub fn rejection(&self) -> Option<&ShortcutRejection> {
        self.refusal().map(|r| &r.rejection)
    }

    /// The chord `on_change` just refused, until another chord starts.
    pub fn refused(&self) -> Option<&Shortcut> {
        self.refusal().and_then(|r| r.chord.as_ref())
    }

    /// The shortcut isn't registered (it failed at launch, say): recording the same chord
    /// proposes it through `on_change` again instead of being a no-op, until a change succeeds.
    pub fn mark_unregistered(&mut self) {
        self.unregistered = true;
    }

    /// Enters capture mode and clears any prior refusal.
    pub fn begin(&mut self) {
        self.phase = Recording::Capturing { refusal: None, finishing: None };
    }

    /// Ends the capture, keeping a finishing key in swallow mode so its repeats and release do
    /// not leak to the rest of the UI.
    pub fn cancel(&mut self) {
        self.phase = match self.phase.finishing() {
            Some(key) => Recording::Swallowing { key },
            None => Recording::Idle,
        };
        self.held = Mods::default();
    }

    /// Returns the display keycaps for the current visual state: the refused chord if one is
    /// shown, otherwise held modifiers while capturing, otherwise the committed shortcut.
    pub fn keycaps(&self) -> Vec<String> {
        if let Some(refused) = self.refused() {
            refused.keycaps()
        } else if self.is_recording() {
            rune::modifier_keycaps(self.held)
        } else {
            self.shortcut.as_ref().map(Shortcut::keycaps).unwrap_or_default()
        }
    }

    fn input(&mut self, event: &PhysicalInput) -> Outcome {
        match *event {
            PhysicalInput::FocusLost => {
                let active = !matches!(self.phase, Recording::Idle);
                self.cancel();
                self.phase = Recording::Idle;
                if active { Outcome::Consumed } else { Outcome::Pass }
            }
            PhysicalInput::Modifiers(mods) => {
                self.hold(mods);
                if self.is_recording() { Outcome::Consumed } else { Outcome::Pass }
            }
            PhysicalInput::Key { key, mods, pressed, repeat, .. } => {
                self.hold(mods);
                if self.phase.finishing() == Some(key) {
                    if !pressed {
                        match self.phase.finishing_mut() {
                            Some(finishing) => *finishing = None,
                            None => self.phase = Recording::Idle,
                        }
                    }
                    return Outcome::Consumed;
                }
                if !self.is_recording() {
                    return Outcome::Pass;
                }
                if !pressed || repeat || is_modifier(key) {
                    return Outcome::Consumed;
                }
                if let Some(finishing) = self.phase.finishing_mut() {
                    *finishing = Some(key);
                }
                if mods == Mods::default() {
                    if key == PhysicalKeyCode::Escape {
                        self.cancel();
                        return Outcome::Consumed;
                    }
                    if key == PhysicalKeyCode::Backspace {
                        return Outcome::Change(None);
                    }
                }
                match Shortcut::from_physical_key(key, mods) {
                    Ok(shortcut) => Outcome::Change(Some(shortcut)),
                    Err(error) => {
                        self.refuse(error, None);
                        Outcome::Consumed
                    }
                }
            }
        }
    }

    /// Pressing another modifier starts a new chord: the refused one and its error go.
    fn hold(&mut self, mods: Mods) {
        let held = self.held;
        if ((mods.ctrl && !held.ctrl)
            || (mods.alt && !held.alt)
            || (mods.shift && !held.shift)
            || (mods.cmd && !held.cmd)
            || (mods.logo && !held.logo))
            && let Some(refusal) = self.phase.refusal_mut()
        {
            *refusal = None;
        }
        self.held = mods;
    }

    /// `chord` was refused with `rejection`: the capture goes on, showing both.
    fn refuse(&mut self, rejection: impl Into<ShortcutRejection>, chord: Option<Shortcut>) {
        if let Some(refusal) = self.phase.refusal_mut() {
            *refusal = Some(Refusal { rejection: rejection.into(), chord });
        }
    }

    /// Processes a physical input event, enforcing `disabled` (while still cancelling on
    /// [`PhysicalInput::FocusLost`]) and `allow_unmodified` modifier requirements.
    pub fn step_physical(
        &mut self,
        event: &PhysicalInput,
        disabled: bool,
        allow_unmodified: bool,
    ) -> ShortcutStep {
        if disabled && !matches!(event, PhysicalInput::FocusLost) {
            return ShortcutStep::Pass;
        }
        match self.input(event) {
            Outcome::Pass => ShortcutStep::Pass,
            Outcome::Consumed => ShortcutStep::Consumed,
            Outcome::Change(next) => {
                if let Some(Err(error)) =
                    next.as_ref().filter(|_| !allow_unmodified).map(Shortcut::require_modifier)
                {
                    self.refuse(error, next);
                    return ShortcutStep::Consumed;
                }
                if self.shortcut == next && !self.unregistered {
                    self.finish_change(next, Ok(()));
                    return ShortcutStep::Consumed;
                }
                ShortcutStep::Propose(next)
            }
        }
    }

    /// Completes a [`ShortcutStep::Propose`] with the application's registration result.
    pub fn finish_change(&mut self, next: Option<Shortcut>, result: Result<(), ShortcutError>) {
        self.finish_validation(next, result.map_err(ShortcutRejection::Error));
    }

    /// Completes a [`ShortcutStep::Propose`] with a [`ShortcutRejection`] validation or
    /// registration result.
    ///
    /// On `Ok(())`, commits `next`, clears any unregistered marker, and exits capture mode
    /// (swallowing repeats/release of the finishing key). On `Err(rejection)`, preserves the
    /// committed shortcut and stays in capture mode with `rejection` exposed via
    /// [`Self::rejection`] (and [`Self::error`] for [`ShortcutRejection::Error`]).
    pub fn finish_validation(
        &mut self,
        next: Option<Shortcut>,
        result: Result<(), ShortcutRejection>,
    ) {
        match result {
            Ok(()) => {
                self.shortcut = next;
                self.unregistered = false;
                self.cancel();
            }
            Err(rejection) => self.refuse(rejection, next),
        }
    }
}

fn is_modifier(key: PhysicalKeyCode) -> bool {
    use PhysicalKeyCode::*;
    matches!(
        key,
        ShiftLeft
            | ShiftRight
            | ControlLeft
            | ControlRight
            | AltLeft
            | AltRight
            | SuperLeft
            | SuperRight
            | Meta
            | Hyper
            | Fn
            | FnLock
    )
}

/// The recorder's default error text, for `error_message` closures to fall back on:
/// `"⇧⌘K is already in use."`, or `"Add ⌘, ⌃ or ⌥."` for a chord without a modifier. The refused
/// chord is `None` when clearing was refused.
pub fn shortcut_error_message(error: &ShortcutError, shortcut: Option<&Shortcut>) -> String {
    shortcut_error_message_for_platform(error, shortcut, cfg!(any(target_os = "macos", target_os = "ios")))
}

fn shortcut_error_message_for_platform(
    error: &ShortcutError,
    shortcut: Option<&Shortcut>,
    apple: bool,
) -> String {
    let Some(shortcut) = shortcut else {
        return if matches!(error, ShortcutError::InvalidAccelerator(_)) {
            "That key can't be part of a shortcut.".into()
        } else {
            "The shortcut couldn't be cleared.".into()
        };
    };
    let chord = shortcut.keycaps().join(if apple { "" } else { "+" });
    match error {
        ShortcutError::InvalidAccelerator(_) if shortcut.require_modifier().is_err() => {
            if apple {
                "Add ⌘, ⌃ or ⌥.".into()
            } else {
                "Add Ctrl, Alt or Super.".into()
            }
        }
        ShortcutError::Conflict => format!("{chord} is already in use."),
        ShortcutError::Unsupported => "This desktop doesn't support global shortcuts.".into(),
        ShortcutError::PermissionDenied => format!("Permission to use {chord} was declined."),
        _ => format!("{chord} couldn't be registered."),
    }
}

/// Formats a [`ShortcutRejection`] for user-facing error display.
///
/// Delegates [`ShortcutRejection::Error`] to [`shortcut_error_message`]. Returns a custom
/// [`ShortcutRejection::Message`] verbatim when non-blank, falling back to
/// [`shortcut_error_message`] when empty or whitespace-only so alerts never render blank.
pub fn shortcut_rejection_message(
    rejection: &ShortcutRejection,
    shortcut: Option<&Shortcut>,
) -> String {
    match rejection {
        ShortcutRejection::Error(error) => shortcut_error_message(error, shortcut),
        ShortcutRejection::Message(message) => {
            if message.trim().is_empty() {
                shortcut_error_message(&ShortcutError::InvalidAccelerator(String::new()), shortcut)
            } else {
                message.clone()
            }
        }
    }
}

/// Shared state-access closure type for [`ShortcutRecorder`].
pub type ShortcutAccess<S> = Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut ShortcutRecorderState>;
/// Shared change-validation callback type for [`ShortcutRecorder`].
pub type ShortcutChange<S> = Rc<dyn Fn(&mut S, Option<&Shortcut>, &mut Tx) -> Result<(), ShortcutError>>;
/// Shared policy-validation / registration callback type for [`ShortcutRecorder`].
pub type ShortcutValidate<S> = Rc<dyn Fn(&mut S, Option<&Shortcut>, &mut Tx) -> Result<(), ShortcutRejection>>;

/// Decorates an arbitrary visual [`El`] with a shortcut recorder's WAI-ARIA `button` role,
/// focusability, disabled state, accessible name / value, and active-recording description.
pub fn decorate_control(
    control: El,
    key: &str,
    state: &ShortcutRecorderState,
    label: Option<String>,
    placeholders: (&str, &str),
    recording_description: &str,
    disabled: bool,
) -> El {
    let mut labels = state.keycaps();
    let placeholder = if state.is_recording() { placeholders.1 } else { placeholders.0 };
    // A single keycap moves out as-is; only two or more are joined into a new `String`.
    let keys = if labels.len() > 1 {
        labels.join(" ")
    } else {
        labels.pop().unwrap_or_else(|| placeholder.to_owned())
    };
    let mut control = control.key(key).role("button").focusable(!disabled).disabled(disabled);
    control = match label {
        Some(name) => control.label(name).a11y_value(keys),
        None => control.label(keys),
    };
    if state.is_recording() && !recording_description.is_empty() {
        control = control.description(recording_description);
    }
    control
}

/// Non-generic, type-erased companion to [`ShortcutRecorder<S>`] backed by
/// [`Lens<ShortcutRecorderState>`] (or [`OptionalLens<ShortcutRecorderState>`] via
/// [`Self::with_optional_lens`]) and [`ShortcutChangeHandler`].
pub struct ErasedShortcutRecorder {
    key: String,
    state: ShortcutRecorderState,
    content: El,
    label: Option<String>,
    idle_placeholder: String,
    recording_placeholder: String,
    recording_description: String,
    disabled: bool,
    unmodified: bool,
    press_access: OptionalLens<ShortcutRecorderState>,
    input_access: OptionalLens<ShortcutRecorderState>,
    on_begin: Option<TxHandler>,
    on_cancel: Option<TxHandler>,
    validate: Option<ShortcutValidateHandler>,
    change: Option<ShortcutChangeHandler>,
}

impl ErasedShortcutRecorder {
    /// Wraps `content` as a non-generic headless shortcut recorder keyed `key`.
    ///
    /// For tolerant dispatch when the active state may not match or the recorder slot may be
    /// absent, use [`Self::with_optional_lens`].
    pub fn new(
        key: impl Into<String>,
        state: &ShortcutRecorderState,
        content: El,
        lens: Lens<ShortcutRecorderState>,
    ) -> Self {
        let opt = Rc::new(pin_opt_lens(move |s| Some(lens(s))));
        Self::with_optional_lens(key, state, content, opt)
    }

    /// Wraps `content` as a non-generic headless shortcut recorder keyed `key` backed by a
    /// tolerant [`OptionalLens<ShortcutRecorderState>`].
    ///
    /// When `lens` returns `None` (for example after a state/stage switch or when an optional
    /// slot is absent), pressing silently no-ops and physical-input events decline (`false`)
    /// without panicking.
    pub fn with_optional_lens(
        key: impl Into<String>,
        state: &ShortcutRecorderState,
        content: El,
        lens: OptionalLens<ShortcutRecorderState>,
    ) -> Self {
        let input_access = Rc::clone(&lens);
        Self::with_access(key, state, content, lens, input_access)
    }

    fn with_access(
        key: impl Into<String>,
        state: &ShortcutRecorderState,
        content: El,
        press_access: OptionalLens<ShortcutRecorderState>,
        input_access: OptionalLens<ShortcutRecorderState>,
    ) -> Self {
        Self {
            key: key.into(),
            state: state.clone(),
            content,
            label: None,
            idle_placeholder: DEFAULT_PLACEHOLDER.to_owned(),
            recording_placeholder: DEFAULT_RECORDING_PLACEHOLDER.to_owned(),
            recording_description: DEFAULT_RECORDING_DESCRIPTION.to_owned(),
            disabled: false,
            unmodified: false,
            press_access,
            input_access,
            on_begin: None,
            on_cancel: None,
            validate: None,
            change: None,
        }
    }

    /// Accessible name describing what the shortcut does.
    pub fn label(mut self, label: impl Into<String>) -> Self { self.label = Some(label.into()); self }
    /// Sets or clears the optional accessible name.
    pub fn label_opt(mut self, label: Option<String>) -> Self { self.label = label; self }
    /// Overrides the fallback text used for the accessible name/value when no keycaps are shown.
    pub fn placeholders(mut self, idle: impl Into<String>, recording: impl Into<String>) -> Self {
        self.idle_placeholder = idle.into();
        self.recording_placeholder = recording.into();
        self
    }
    /// Overrides the accessible description announced while actively recording.
    pub fn recording_description(mut self, desc: impl Into<String>) -> Self { self.recording_description = desc.into(); self }
    /// Installs a pre-erased [`TxHandler`] invoked once when a press transitions the recorder
    /// into active capture mode (not re-fired when pressed while already recording).
    pub fn on_begin_handler(mut self, handler: TxHandler) -> Self { self.on_begin = Some(handler); self }
    /// Installs an optional pre-erased [`TxHandler`] for capture begin.
    pub fn on_begin_handler_opt(mut self, handler: Option<TxHandler>) -> Self { self.on_begin = handler; self }
    /// Installs a pre-erased [`TxHandler`] invoked on every exit from active capture that skips
    /// `on_validate` / `on_change` (bare `Escape`, `FocusLost` while recording even when
    /// disabled, and unchanged-chord no-ops; never when already idle or swallowing). Direct calls
    /// to [`ShortcutRecorderState::cancel`] do not pass through this builder hook.
    pub fn on_cancel_handler(mut self, handler: TxHandler) -> Self { self.on_cancel = Some(handler); self }
    /// Installs an optional pre-erased [`TxHandler`] for capture cancel.
    pub fn on_cancel_handler_opt(mut self, handler: Option<TxHandler>) -> Self { self.on_cancel = handler; self }
    /// Installs a pre-erased [`ShortcutValidateHandler`] invoked on proposed chord changes.
    ///
    /// Can be used standalone (returning `Err(ShortcutRejection::Message(_))` for custom policy
    /// copy or `Err(ShortcutRejection::Error(_))` for registration failures) or combined with
    /// [`Self::on_change_handler`], in which case `validate` runs first and short-circuits
    /// `change` on `Err`. Returning `Ok(())` when `on_change_handler` is unset commits the chord.
    pub fn on_validate_handler(mut self, validate: ShortcutValidateHandler) -> Self { self.validate = Some(validate); self }
    /// Installs an optional pre-erased [`ShortcutValidateHandler`].
    pub fn on_validate_handler_opt(mut self, validate: Option<ShortcutValidateHandler>) -> Self { self.validate = validate; self }
    /// Installs a pre-erased [`ShortcutChangeHandler`] invoked on proposed chord changes.
    pub fn on_change_handler(mut self, change: ShortcutChangeHandler) -> Self { self.change = Some(change); self }
    /// Installs an optional pre-erased [`ShortcutChangeHandler`].
    pub fn on_change_handler_opt(mut self, change: Option<ShortcutChangeHandler>) -> Self { self.change = change; self }
    /// Whether chords without a primary modifier are proposed instead of refused locally (default `false`).
    pub fn allow_unmodified(mut self, allow: bool) -> Self { self.unmodified = allow; self }
    /// Disables pressing and capturing on the control (still cancelling active capture on `FocusLost`).
    pub fn disabled(mut self, disabled: bool) -> Self { self.disabled = disabled; self }
    /// Marks an error message element with `key("error")` and `role("alert")`.
    pub fn error_alert(content: El) -> El { content.key("error").role("alert") }

    /// Returns `content` decorated with ARIA semantics, press-to-record, and physical-input
    /// capture handling.
    pub fn build(self) -> El {
        let disabled = self.disabled;
        let unmodified = self.unmodified;
        let mut control = decorate_control(
            self.content,
            &self.key,
            &self.state,
            self.label,
            (&self.idle_placeholder, &self.recording_placeholder),
            &self.recording_description,
            disabled,
        );
        if !disabled {
            let access = self.press_access;
            let on_begin = self.on_begin;
            control = control.on_press(TxHandler::from_erased(move |mut s, tx| {
                let entered = {
                    let Some(st) = access(s.reborrow()) else { return };
                    let was_recording = st.is_recording();
                    st.begin();
                    !was_recording
                };
                if entered && let Some(f) = on_begin.as_ref() {
                    f.call(s, tx);
                }
            }));
        }
        let access = self.input_access;
        let on_cancel = self.on_cancel;
        let validate = self.validate;
        let change = self.change;
        control.on_physical_input_handler(PhysicalInputHandler::from_erased(move |mut s, event, tx| {
            let (step, cancelled) = {
                let Some(st) = access(s.reborrow()) else { return false };
                let was_recording = st.is_recording();
                let step = st.step_physical(event, disabled, unmodified);
                let cancelled = was_recording && !st.is_recording();
                (step, cancelled)
            };
            match step {
                ShortcutStep::Pass => false,
                ShortcutStep::Consumed => {
                    if cancelled && let Some(f) = on_cancel.as_ref() {
                        f.call(s, tx);
                    }
                    true
                }
                ShortcutStep::Propose(next) => {
                    let mut result = match validate.as_ref() {
                        Some(f) => f(s.reborrow(), next.as_ref(), tx),
                        None => Ok(()),
                    };
                    if result.is_ok() && let Some(f) = change.as_ref() {
                        result = f(s.reborrow(), next.as_ref(), tx).map_err(ShortcutRejection::Error);
                    }
                    if let Some(st) = access(s) {
                        st.finish_validation(next, result);
                    }
                    true
                }
            }
        }))
    }
}

/// Headless shortcut recorder wrapping a caller-supplied visual [`El`] with `role="button"`,
/// focusability, accessible name / value / recording description, press-to-record activation, and
/// physical-input capture wiring. Thin state-typed wrapper over [`ErasedShortcutRecorder`].
pub struct ShortcutRecorder<S>(ErasedShortcutRecorder, PhantomData<fn(&mut S)>);

impl<S: 'static> ShortcutRecorder<S> {
    /// Wraps `content` as a headless shortcut recorder keyed `key`.
    pub fn new(
        key: impl Into<String>,
        state: &ShortcutRecorderState,
        content: El,
        access: impl for<'a> Fn(&'a mut S) -> &'a mut ShortcutRecorderState + 'static,
    ) -> Self {
        Self::from_rc(key, state, content, Rc::new(access))
    }

    /// Creates a headless recorder from a pre-wrapped [`ShortcutAccess`] handle.
    pub fn from_rc(
        key: impl Into<String>,
        state: &ShortcutRecorderState,
        content: El,
        access: ShortcutAccess<S>,
    ) -> Self {
        let input_access = Rc::clone(&access);
        let press = Rc::new(pin_opt_lens(move |s| Some(access(s.downcast::<S>()))));
        let input = Rc::new(pin_opt_lens(move |s| s.cast::<S>().map(|st| input_access(st))));
        Self(ErasedShortcutRecorder::with_access(key, state, content, press, input), PhantomData)
    }

    /// Unwraps the underlying type-erased [`ErasedShortcutRecorder`].
    pub fn into_erased(self) -> ErasedShortcutRecorder { self.0 }
    /// Accessible name describing what the shortcut does.
    pub fn label(mut self, label: impl Into<String>) -> Self { self.0 = self.0.label(label); self }
    /// Sets or clears the optional accessible name.
    pub fn label_opt(mut self, label: Option<String>) -> Self { self.0 = self.0.label_opt(label); self }
    /// Overrides the fallback text used for the accessible name/value when no keycaps are shown.
    pub fn placeholders(mut self, idle: impl Into<String>, recording: impl Into<String>) -> Self { self.0 = self.0.placeholders(idle, recording); self }
    /// Overrides the accessible description announced while actively recording.
    pub fn recording_description(mut self, desc: impl Into<String>) -> Self { self.0 = self.0.recording_description(desc); self }
    /// Registers a callback invoked once when a press transitions the recorder into active
    /// capture mode (not re-fired when pressed while already recording).
    pub fn on_begin(mut self, begin: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.0 = self.0.on_begin_handler(TxHandler::new(begin));
        self
    }
    /// Registers a callback invoked on every exit from active capture that skips
    /// `on_validate` / `on_change` (bare `Escape`, `FocusLost` while recording even when
    /// disabled, and unchanged-chord no-ops; never when already idle or swallowing). Direct calls
    /// to [`ShortcutRecorderState::cancel`] do not pass through this builder hook.
    pub fn on_cancel(mut self, cancel: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.0 = self.0.on_cancel_handler(TxHandler::new(cancel));
        self
    }
    /// Registers a policy-validation / registration callback returning [`ShortcutRejection`].
    ///
    /// Runs before [`Self::on_change`] when both are installed, short-circuiting on `Err`, and
    /// commits directly on `Ok(())` when `on_change` is unset.
    pub fn on_validate(
        self,
        validate: impl Fn(&mut S, Option<&Shortcut>, &mut Tx) -> Result<(), ShortcutRejection> + 'static,
    ) -> Self {
        self.on_validate_rc(Some(Rc::new(validate)))
    }
    /// Installs a pre-wrapped optional [`ShortcutValidate`] callback.
    pub fn on_validate_rc(mut self, validate: Option<ShortcutValidate<S>>) -> Self {
        self.0 = self.0.on_validate_handler_opt(validate.map(|f| -> ShortcutValidateHandler {
            Rc::new(move |s, sc, tx| f(s.downcast::<S>(), sc, tx))
        }));
        self
    }
    /// Registers the validation / registration callback invoked on proposed chord changes.
    pub fn on_change(
        self,
        change: impl Fn(&mut S, Option<&Shortcut>, &mut Tx) -> Result<(), ShortcutError> + 'static,
    ) -> Self {
        self.on_change_rc(Some(Rc::new(change)))
    }
    /// Installs a pre-wrapped optional [`ShortcutChange`] callback.
    pub fn on_change_rc(mut self, change: Option<ShortcutChange<S>>) -> Self {
        self.0 = self.0.on_change_handler_opt(change.map(|f| -> ShortcutChangeHandler {
            Rc::new(move |s, sc, tx| f(s.downcast::<S>(), sc, tx))
        }));
        self
    }
    /// Whether chords without a primary modifier are proposed instead of refused locally (default `false`).
    pub fn allow_unmodified(mut self, allow: bool) -> Self { self.0 = self.0.allow_unmodified(allow); self }
    /// Disables pressing and capturing on the control (still cancelling active capture on `FocusLost`).
    pub fn disabled(mut self, disabled: bool) -> Self { self.0 = self.0.disabled(disabled); self }
    /// Marks an error message element with `key("error")` and `role("alert")`.
    pub fn error_alert(content: El) -> El { ErasedShortcutRecorder::error_alert(content) }
    /// Returns `content` decorated with ARIA semantics, press-to-record, and physical-input capture.
    pub fn build(self) -> El { self.0.build() }
}

#[cfg(test)]
#[path = "shortcut_tests.rs"]
mod tests;