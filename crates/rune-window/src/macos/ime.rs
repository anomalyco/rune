//! Pure AppKit-free macOS `NSTextInputClient` and `keyDown:` IME state machines.

use crate::window::ImePurpose;

/// Per-view IME lifecycle state.
#[derive(Debug, Eq, PartialEq, Clone, Copy, Default)]
pub(crate) enum ImeState {
    #[default]
    Disabled,
    Ground,
    Preedit,
    Committed,
}

#[derive(Debug, Eq, PartialEq, Clone, Copy, Default)]
enum KeyDownPhase {
    #[default]
    Idle,
    Active,
    Committed,
}

#[derive(Debug, Eq, PartialEq, Clone, Copy, Default)]
enum MouseDownPhase {
    #[default]
    Idle,
    Active,
    Committed,
}

#[derive(Debug, Eq, PartialEq, Clone, Copy, Default)]
pub(crate) enum DiscardPhase {
    #[default]
    Idle,
    Active,
}

/// Decision returned by [`MacosIme::finish_mouse_down`].
#[derive(Debug, Eq, PartialEq, Clone, Copy)]
pub(crate) enum MouseDownAction {
    None,
    ClearOnly,
    CommitUnmarked,
    ClearAndCommit,
}

/// Decision returned by [`MacosIme::insert_text`].
#[derive(Debug, Eq, PartialEq, Clone, Copy)]
pub(crate) enum InsertTextAction {
    CommitMarked,
    CommitDirect,
    None,
}

/// Decision returned by [`MacosIme::unmark_text`].
#[derive(Debug, Eq, PartialEq, Clone, Copy)]
pub(crate) enum UnmarkTextAction {
    None,
    DiscardSilent,
    ClearOnly,
    ClearAndCommit,
}

/// Lifecycle state of `RuneView`'s lazy `NSTextInputContext`.
#[derive(Debug, Eq, PartialEq, Clone, Copy, Default)]
pub(crate) enum InputContextState {
    #[default]
    Uncreated,
    Created,
}

/// Side effect for `RuneView::set_ime_allowed` to perform on its `NSTextInputContext`.
#[derive(Debug, Eq, PartialEq, Clone, Copy)]
pub(crate) enum InputContextAction {
    None,
    Activate,
    DeactivateIfCurrent,
}

/// Explicit state machine gating lazy `NSTextInputContext` creation and activation.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LazyInputContext {
    state: InputContextState,
}

impl LazyInputContext {
    pub(crate) fn is_created(&self) -> bool {
        self.state == InputContextState::Created
    }

    pub(crate) fn mark_created(&mut self) {
        self.state = InputContextState::Created;
    }

    pub(crate) fn should_expose(&self, ime_allowed: bool, has_marked_text: bool) -> bool {
        ime_allowed || has_marked_text
    }

    pub(crate) fn on_ime_allowed_changed(
        &self,
        ime_allowed: bool,
        is_active_first_responder: bool,
    ) -> InputContextAction {
        if ime_allowed {
            if is_active_first_responder {
                InputContextAction::Activate
            } else {
                InputContextAction::None
            }
        } else if self.is_created() {
            InputContextAction::DeactivateIfCurrent
        } else {
            InputContextAction::None
        }
    }

    /// Returns [`InputContextAction::Activate`] when the view becomes the active first responder
    /// of a key window while IME is already allowed (for example, when `set_ime_allowed(true)`
    /// ran before the window became key or before `RuneView` became first responder).
    pub(crate) fn on_responder_activated(
        &self,
        ime_allowed: bool,
        is_key_window: bool,
    ) -> InputContextAction {
        if ime_allowed && is_key_window {
            InputContextAction::Activate
        } else {
            InputContextAction::None
        }
    }
}

/// Saved per-`keyDown:` fields restored when a (possibly nested) `keyDown:` finishes or unwinds.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct KeyDownFrame {
    old_state: ImeState,
    prev_phase: KeyDownPhase,
    prev_forward: bool,
    prev_saw_callback: bool,
}

impl KeyDownFrame {
    pub(crate) fn old_state(&self) -> ImeState {
        self.old_state
    }
}

/// Whether a `keyDown:` is an Option dead-key candidate whose initial `setMarkedText:` preedit
/// should be held and paired with a `Key::Dead` press so key handlers get first refusal.
pub(crate) fn should_defer_option_dead_key(
    was_composing: bool,
    is_repeat: bool,
    alt: bool,
    ctrl: bool,
    cmd: bool,
    option_as_alt: bool,
    chars: Option<&str>,
) -> bool {
    !was_composing
        && !is_repeat
        && alt
        && !ctrl
        && !cmd
        && !option_as_alt
        && chars.is_none_or(str::is_empty)
}

/// Returns the single non-control accent scalar of a dead-key preedit string, if any.
pub(crate) fn single_dead_key_accent(preedit: &str) -> Option<char> {
    let mut chars = preedit.chars();
    let ch = chars.next()?;
    (chars.next().is_none() && !ch.is_control()).then_some(ch)
}

/// Explicit macOS `NSTextInputClient` / `keyDown:` IME state machine.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct MacosIme {
    state: ImeState,
    key_down_phase: KeyDownPhase,
    mouse_down_phase: MouseDownPhase,
    discard_phase: DiscardPhase,
    forward_key_to_app: bool,
    saw_insert_or_command: bool,
    purpose: ImePurpose,
}

/// Allows `\n`/`\r` only alongside non-whitespace content; rejects all other control scalars.
fn is_text_insertion(text: &str) -> bool {
    let mut has_break = false;
    let mut has_content = false;
    for ch in text.chars() {
        if matches!(ch, '\n' | '\r') {
            has_break = true;
        } else if ch.is_control() {
            return false;
        } else if !ch.is_whitespace() {
            has_content = true;
        }
    }
    !has_break || has_content
}

impl MacosIme {
    pub(crate) fn state(&self) -> ImeState {
        self.state
    }

    pub(crate) fn is_enabled(&self) -> bool {
        !matches!(self.state, ImeState::Disabled)
    }

    pub(crate) fn set_purpose(&mut self, purpose: ImePurpose) {
        self.purpose = purpose;
    }

    /// Returns whether `keyDown:` should route through AppKit's input context.
    ///
    /// For [`ImePurpose::Terminal`], auto-repeat events bypass IME dispatch when no composition is
    /// active so PressAndHold does not suppress repeated letters. Checking `!has_marked_text` also
    /// keeps repeats routed to IME if `doCommandBySelector:` reset `state` to `Ground` while marked
    /// text remained active.
    pub(crate) fn should_route_key_down_to_ime(
        &self,
        ime_allowed: bool,
        is_repeat: bool,
        has_marked_text: bool,
    ) -> bool {
        ime_allowed
            && !(self.purpose == ImePurpose::Terminal
                && is_repeat
                && !has_marked_text
                && !matches!(self.state, ImeState::Preedit | ImeState::Committed))
    }

    pub(crate) fn disable(&mut self) -> bool {
        let was_enabled = self.is_enabled();
        self.state = ImeState::Disabled;
        self.key_down_phase = KeyDownPhase::Idle;
        self.mouse_down_phase = MouseDownPhase::Idle;
        self.discard_phase = DiscardPhase::Idle;
        self.forward_key_to_app = false;
        self.saw_insert_or_command = false;
        // Preserve `self.purpose`: `ImeSync::step_input` retains the last-sent purpose across
        // blur/refocus and re-emits `SetAllowed(true)` without resending `SetPurpose`.
        was_enabled
    }

    pub(crate) fn begin_discard_marked_text(&mut self) -> DiscardPhase {
        let prev = self.discard_phase;
        self.discard_phase = DiscardPhase::Active;
        prev
    }

    pub(crate) fn finish_discard_marked_text(&mut self, prev: DiscardPhase) {
        self.discard_phase = prev;
        if prev == DiscardPhase::Idle && self.is_enabled() {
            self.state = ImeState::Ground;
        }
    }

    pub(crate) fn on_input_source_changed(&mut self, has_marked_text: bool) -> bool {
        if self.is_enabled() && !has_marked_text {
            self.disable();
            true
        } else {
            false
        }
    }

    pub(crate) fn begin_key_down(&mut self) -> KeyDownFrame {
        let frame = KeyDownFrame {
            old_state: self.state,
            prev_phase: self.key_down_phase,
            prev_forward: self.forward_key_to_app,
            prev_saw_callback: self.saw_insert_or_command,
        };
        self.key_down_phase = KeyDownPhase::Active;
        self.forward_key_to_app = false;
        self.saw_insert_or_command = false;
        frame
    }

    pub(crate) fn set_marked_text(&mut self, has_marked_text: bool) -> bool {
        let emit_enabled = self.state == ImeState::Disabled;
        if has_marked_text {
            self.state = ImeState::Preedit;
            self.forward_key_to_app = false;
        } else {
            self.state = ImeState::Ground;
        }
        emit_enabled
    }

    /// Handles `-[NSTextInputClient unmarkText]`: accepts active marked text as committed input
    /// (matching `NSTextView` and Apple's `NSTextInputClient` contract) and ignores calls with no
    /// marked text (while returning `ImeState::Committed` to `Ground`). Re-entrant callbacks
    /// triggered by `RuneView::discard_marked_text` clear marked text silently without committing.
    pub(crate) fn unmark_text(&mut self, has_marked_text: bool, text: &str) -> UnmarkTextAction {
        if self.discard_phase == DiscardPhase::Active {
            if self.is_enabled() {
                self.state = ImeState::Ground;
            }
            return if has_marked_text {
                UnmarkTextAction::DiscardSilent
            } else {
                UnmarkTextAction::None
            };
        }
        if !has_marked_text {
            if self.is_enabled() {
                self.state = ImeState::Ground;
            }
            return UnmarkTextAction::None;
        }
        let committable = self.is_enabled() && !text.is_empty() && is_text_insertion(text);
        if self.is_enabled() {
            if committable && self.key_down_phase != KeyDownPhase::Idle {
                self.state = ImeState::Committed;
                self.key_down_phase = KeyDownPhase::Committed;
            } else {
                self.state = ImeState::Ground;
            }
        }
        if committable {
            if self.mouse_down_phase == MouseDownPhase::Active {
                self.mouse_down_phase = MouseDownPhase::Committed;
            }
            UnmarkTextAction::ClearAndCommit
        } else {
            UnmarkTextAction::ClearOnly
        }
    }

    pub(crate) fn insert_text(&mut self, has_marked_text: bool, text: &str) -> InsertTextAction {
        let has_control = text.chars().any(char::is_control);
        let insertable = is_text_insertion(text);

        if has_marked_text && self.is_enabled() && insertable {
            if self.key_down_phase == KeyDownPhase::Idle {
                self.state = ImeState::Ground;
            } else {
                self.state = ImeState::Committed;
                self.key_down_phase = KeyDownPhase::Committed;
            }
            if self.mouse_down_phase == MouseDownPhase::Active {
                self.mouse_down_phase = MouseDownPhase::Committed;
            }
            return InsertTextAction::CommitMarked;
        }

        if self.key_down_phase == KeyDownPhase::Idle
            && !has_marked_text
            && !text.is_empty()
            && insertable
        {
            if self.state == ImeState::Committed {
                self.state = ImeState::Ground;
            }
            if self.mouse_down_phase == MouseDownPhase::Active {
                self.mouse_down_phase = MouseDownPhase::Committed;
            }
            return InsertTextAction::CommitDirect;
        }

        if self.key_down_phase == KeyDownPhase::Active {
            self.saw_insert_or_command = true;
        } else if self.key_down_phase == KeyDownPhase::Committed && !text.is_empty() && !has_control {
            self.forward_key_to_app = true;
        }

        InsertTextAction::None
    }

    pub(crate) fn do_command_by_selector(&mut self, has_marked_text: bool, is_noop: bool) -> bool {
        if self.key_down_phase == KeyDownPhase::Committed && is_noop {
            return false;
        }

        let record = !is_noop && self.key_down_phase != KeyDownPhase::Idle;
        if self.key_down_phase != KeyDownPhase::Idle {
            self.forward_key_to_app = true;
            self.saw_insert_or_command = true;
        }

        if has_marked_text && self.state == ImeState::Preedit {
            self.state = ImeState::Ground;
        }
        record
    }

    pub(crate) fn finish_key_down(&mut self, frame: KeyDownFrame, handled_by_ime: bool) -> bool {
        let committed_in_key_down = self.key_down_phase == KeyDownPhase::Committed;
        let forward = self.forward_key_to_app;
        let saw_callback = self.saw_insert_or_command;
        self.restore_key_down(frame);

        let had_ime_input = match self.state {
            ImeState::Committed => {
                self.state = ImeState::Ground;
                true
            }
            ImeState::Preedit => true,
            _ => committed_in_key_down || frame.old_state != self.state || (handled_by_ime && !saw_callback),
        };

        !had_ime_input || forward
    }

    pub(crate) fn restore_key_down(&mut self, frame: KeyDownFrame) {
        self.key_down_phase = frame.prev_phase;
        self.forward_key_to_app = frame.prev_forward;
        self.saw_insert_or_command = frame.prev_saw_callback;
    }

    pub(crate) fn begin_mouse_down(&mut self, has_marked_text: bool) -> bool {
        if !has_marked_text {
            self.mouse_down_phase = MouseDownPhase::Idle;
            return false;
        }
        self.mouse_down_phase = MouseDownPhase::Active;
        true
    }

    pub(crate) fn finish_mouse_down(
        &mut self,
        has_marked_text: bool,
        text: &str,
    ) -> MouseDownAction {
        let phase = self.mouse_down_phase;
        self.mouse_down_phase = MouseDownPhase::Idle;
        if phase == MouseDownPhase::Idle {
            return MouseDownAction::None;
        }
        let committable = !text.is_empty() && is_text_insertion(text);
        if phase == MouseDownPhase::Committed {
            if has_marked_text {
                if self.is_enabled() {
                    self.state = ImeState::Ground;
                }
                return MouseDownAction::ClearOnly;
            }
            return MouseDownAction::None;
        }
        if has_marked_text {
            if self.is_enabled() {
                self.state = ImeState::Ground;
            }
            if committable {
                MouseDownAction::ClearAndCommit
            } else {
                MouseDownAction::ClearOnly
            }
        } else if committable {
            MouseDownAction::CommitUnmarked
        } else {
            MouseDownAction::None
        }
    }

    pub(crate) fn should_emit_key_up(&self) -> bool {
        matches!(self.state, ImeState::Ground | ImeState::Disabled)
    }
}
