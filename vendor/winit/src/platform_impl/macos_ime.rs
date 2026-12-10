//! Rune: pure-Rust state machine for macOS `NSTextInputClient` / `keyDown:` IME transitions,
//! used by `platform_impl::macos::view::WinitView` and unit-tested on all platforms.

/// Per-view IME lifecycle state.
#[derive(Debug, Eq, PartialEq, Clone, Copy, Default)]
pub(crate) enum ImeState {
    #[default]
    /// The IME events are disabled.
    Disabled,

    /// The ground state of enabled IME input. Both preedit and regular keyboard input can start
    /// from here.
    Ground,

    /// The IME is in preedit.
    Preedit,

    /// The text was just committed; resets to `Ground` when the enclosing `keyDown:` finishes.
    Committed,
}

/// Phase within a single `keyDown:` -> `interpretKeyEvents:` call.
#[derive(Debug, Eq, PartialEq, Clone, Copy, Default)]
enum KeyDownPhase {
    /// Outside `keyDown:` (e.g. Emoji & Symbols picker, dictation, press-and-hold popover click,
    /// or another external `NSTextInputClient` insert).
    #[default]
    Idle,

    /// Inside `keyDown:` -> `interpretKeyEvents:`, before any marked-text commit.
    Active,

    /// Marked text was committed via `insertText:replacementRange:` during this `keyDown:`.
    /// Stays set even if `unmarkText` or empty `setMarkedText:` subsequently transitions
    /// `ImeState` to `Ground` within the same `interpretKeyEvents:` call.
    Committed,
}

/// Phase within a single `mouseDown:` / `rightMouseDown:` / `otherMouseDown:` marked-text
/// flush (`-[NSTextInputContext handleEvent:]` plus fallback `discardMarkedText`).
#[derive(Debug, Eq, PartialEq, Clone, Copy, Default)]
enum MouseDownPhase {
    /// Outside a mouse-down marked-text flush.
    #[default]
    Idle,

    /// Inside a mouse-down marked-text flush, before any `insertText:` commit.
    Active,

    /// `insertText:replacementRange:` committed during this mouse-down flush.
    Committed,
}

/// Decision returned by [`MacosIme::finish_mouse_down`].
#[derive(Debug, Eq, PartialEq, Clone, Copy)]
pub(crate) enum MouseDownAction {
    /// Nothing left to emit (no marked text existed, `insertText:` already committed, or IME
    /// disabled re-entrantly).
    None,
    /// Clear remaining `marked_text` and emit empty `Ime::Preedit` without committing (for
    /// example after a commit left residual marked text, or when marked text holds only control
    /// characters).
    ClearOnly,
    /// `marked_text` was cleared by `unmarkText` or empty `setMarkedText:` without an
    /// `insertText:` commit: emit `Ime::Commit` with the pre-flush marked text so the
    /// composition becomes text rather than vanishing.
    CommitUnmarked,
    /// `marked_text` survived `handleEvent:` and `discardMarkedText`: clear `marked_text`,
    /// return to `Ground`, emit empty `Ime::Preedit`, and emit `Ime::Commit` with the remaining
    /// marked text.
    ClearAndCommit,
}

/// Decision returned by [`MacosIme::insert_text`].
#[derive(Debug, Eq, PartialEq, Clone, Copy)]
pub(crate) enum InsertTextAction {
    /// Commit the marked text: clear `marked_text`, emit empty `Ime::Preedit`, emit `Ime::Commit`.
    CommitMarked,
    /// Commit directly inserted text outside `keyDown:` with no marked text (for example from
    /// the Emoji & Symbols picker or dictation): emit `Ime::Commit` without changing IME state.
    CommitDirect,
    /// Do not emit an IME event; any follow-up key forwarding is recorded on the state machine.
    None,
}

/// Lifecycle state of `WinitView`'s lazy `NSTextInputContext`.
#[derive(Debug, Eq, PartialEq, Clone, Copy, Default)]
pub(crate) enum InputContextState {
    /// `-[NSView inputContext]` (`super`) has not been called on this view yet.
    #[default]
    Uncreated,
    /// `-[NSView inputContext]` (`super`) has instantiated and cached an `NSTextInputContext`.
    Created,
}

/// Side effect for `WinitView::set_ime_allowed` to perform on its `NSTextInputContext`.
#[derive(Debug, Eq, PartialEq, Clone, Copy)]
pub(crate) enum InputContextAction {
    /// Do not create, activate, or deactivate `NSTextInputContext`.
    None,
    /// Fetch `[super inputContext]` (creating it lazily if needed) and call `activate`.
    Activate,
    /// Fetch the already-created `[super inputContext]` and call `deactivate` if it is currently
    /// `NSTextInputContext.currentInputContext`.
    DeactivateIfCurrent,
}

/// Tracks whether `WinitView` has created AppKit's `NSTextInputContext` and decides when
/// `-[WinitView inputContext]` exposes it and when `set_ime_allowed` activates or deactivates it.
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

    /// Whether `-[WinitView inputContext]` should call `[super inputContext]` rather than
    /// returning `nil` (matching Apple's `-[NSView inputContext]` contract and Chromium's
    /// `BridgedContentView`).
    pub(crate) fn should_expose(&self, ime_allowed: bool, has_marked_text: bool) -> bool {
        ime_allowed || has_marked_text
    }

    /// Decides the `NSTextInputContext` transition when `ime_allowed` changes.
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
}

/// Tracks macOS `WinitView` IME state across `setMarkedText:`, `unmarkText`,
/// `insertText:replacementRange:`, `doCommandBySelector:`, `keyDown:`, and `keyUp:`.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct MacosIme {
    state: ImeState,
    key_down_phase: KeyDownPhase,
    mouse_down_phase: MouseDownPhase,
    forward_key_to_app: bool,
}

impl MacosIme {
    pub(crate) fn state(&self) -> ImeState {
        self.state
    }

    pub(crate) fn is_enabled(&self) -> bool {
        !matches!(self.state, ImeState::Disabled)
    }

    /// Transitions to `Disabled`, returning whether IME was previously enabled.
    pub(crate) fn disable(&mut self) -> bool {
        let was_enabled = self.is_enabled();
        self.state = ImeState::Disabled;
        self.key_down_phase = KeyDownPhase::Idle;
        self.mouse_down_phase = MouseDownPhase::Idle;
        self.forward_key_to_app = false;
        was_enabled
    }

    /// Called at the start of `keyDown:` when `selectedKeyboardInputSource` differs from the last
    /// recorded input source.
    ///
    /// Keeps an active marked-text composition enabled so `interpretKeyEvents:` can commit it via
    /// `insertText:replacementRange:`. Once marked text is gone, disables the IME and returns
    /// `true` so the caller updates its recorded input source and emits `Ime::Disabled`.
    pub(crate) fn on_input_source_changed(&mut self, has_marked_text: bool) -> bool {
        if self.is_enabled() && !has_marked_text {
            self.disable();
            true
        } else {
            false
        }
    }

    /// Called at the start of `keyDown:` before `interpretKeyEvents:`.
    /// Returns the `ImeState` prior to `interpretKeyEvents:`.
    pub(crate) fn begin_key_down(&mut self) -> ImeState {
        self.key_down_phase = KeyDownPhase::Active;
        self.forward_key_to_app = false;
        self.state
    }

    /// Called from `setMarkedText:selectedRange:replacementRange:` after updating `marked_text`.
    /// Returns `true` if `Ime::Enabled` should be emitted first.
    pub(crate) fn set_marked_text(&mut self, has_marked_text: bool) -> bool {
        let emit_enabled = self.state == ImeState::Disabled;
        if has_marked_text {
            self.state = ImeState::Preedit;
            self.forward_key_to_app = false;
        } else {
            // Preserve `key_down_phase` so a trailing `insertText:` or `doCommandBySelector:`
            // after commit + `setMarkedText("")` in the same `interpretKeyEvents:` still sees
            // that this key committed marked text.
            self.state = ImeState::Ground;
        }
        emit_enabled
    }

    /// Called from `unmarkText` after clearing `marked_text`.
    /// Returns `true` if IME was enabled.
    pub(crate) fn unmark_text(&mut self) -> bool {
        if self.is_enabled() {
            // Preserve `key_down_phase` across `unmarkText` inside the same `keyDown:`.
            self.state = ImeState::Ground;
            true
        } else {
            false
        }
    }

    /// Called from `insertText:replacementRange:` before clearing `marked_text`.
    pub(crate) fn insert_text(&mut self, has_marked_text: bool, text: &str) -> InsertTextAction {
        let has_control = text.chars().any(char::is_control);

        if has_marked_text && self.is_enabled() && !has_control {
            if self.key_down_phase == KeyDownPhase::Idle {
                // External commit outside `keyDown:` (for example clicking a candidate or picking
                // an emoji while marked text is active): return directly to `Ground` so the next
                // `keyDown:` is not treated as part of this commit and swallowed.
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

        // Outside `keyDown:` with no marked text (Emoji & Symbols picker, dictation,
        // press-and-hold popover click, text services): commit non-empty, non-control text
        // directly without perturbing IME state or the next keypress.
        if self.key_down_phase == KeyDownPhase::Idle
            && !has_marked_text
            && !text.is_empty()
            && !has_control
        {
            if self.state == ImeState::Committed {
                self.state = ImeState::Ground;
            }
            if self.mouse_down_phase == MouseDownPhase::Active {
                self.mouse_down_phase = MouseDownPhase::Committed;
            }
            return InsertTextAction::CommitDirect;
        }

        // After committing marked text in the same `keyDown:`, a follow-up `insertText:` with
        // non-empty, non-control text (such as Space ending a Vietnamese Telex word, or ASCII
        // punctuation/digits after a Korean syllable) means the input method committed the
        // preedit and let AppKit deliver the triggering key. Forward it as `KeyboardInput`.
        if self.key_down_phase == KeyDownPhase::Committed && !text.is_empty() && !has_control {
            self.forward_key_to_app = true;
        }

        InsertTextAction::None
    }

    /// Called from `doCommandBySelector:`.
    /// Returns `true` when a non-`noop:` selector arrived during an active `keyDown:` pass and
    /// should be recorded alongside the forwarded `KeyboardInput` event.
    pub(crate) fn do_command_by_selector(&mut self, has_marked_text: bool, is_noop: bool) -> bool {
        if self.key_down_phase == KeyDownPhase::Committed && is_noop {
            return false;
        }

        let record = !is_noop && self.key_down_phase != KeyDownPhase::Idle;
        if self.key_down_phase != KeyDownPhase::Idle {
            self.forward_key_to_app = true;
        }

        if has_marked_text && self.state == ImeState::Preedit {
            // Leave preedit so that we also report the key-up for this key.
            self.state = ImeState::Ground;
        }
        record
    }

    /// Called at the end of `keyDown:` after `interpretKeyEvents:`.
    /// Returns `true` if `WindowEvent::KeyboardInput` (Pressed) should be queued.
    pub(crate) fn finish_key_down(&mut self, old_state: ImeState) -> bool {
        let committed_in_key_down = self.key_down_phase == KeyDownPhase::Committed;
        self.key_down_phase = KeyDownPhase::Idle;
        let forward = self.forward_key_to_app;
        self.forward_key_to_app = false;

        let had_ime_input = match self.state {
            ImeState::Committed => {
                // Allow normal input after the commit.
                self.state = ImeState::Ground;
                true
            },
            ImeState::Preedit => true,
            // `keyDown:` could have committed and then received `unmarkText` / empty
            // `setMarkedText:` (returning to `Ground`), or cleared an existing preedit.
            _ => committed_in_key_down || old_state != self.state,
        };

        !had_ime_input || forward
    }

    /// Called at the start of `mouseDown:` / `rightMouseDown:` / `otherMouseDown:`.
    /// Returns `true` when marked text is active and the caller should forward the event to
    /// `NSTextInputContext` (`handleEvent:` + fallback `discardMarkedText`) and then call
    /// [`Self::finish_mouse_down`].
    pub(crate) fn begin_mouse_down(&mut self, has_marked_text: bool) -> bool {
        if !has_marked_text {
            self.mouse_down_phase = MouseDownPhase::Idle;
            return false;
        }
        self.mouse_down_phase = MouseDownPhase::Active;
        true
    }

    /// Called after `handleEvent:` (and fallback `discardMarkedText`) during a mouse-down flush.
    /// Guarantees marked text is cleared and committed exactly once without wiping compositions
    /// when `unmarkText` ran without `insertText:`, while skipping control-only text or
    /// re-entrantly disabled IME sessions.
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
        let committable = !text.is_empty() && !text.chars().any(char::is_control);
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

    /// Returns `true` if `keyUp:` should emit `WindowEvent::KeyboardInput` (Released).
    pub(crate) fn should_emit_key_up(&self) -> bool {
        matches!(self.state, ImeState::Ground | ImeState::Disabled)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ImeState, InputContextAction, InputContextState, InsertTextAction, LazyInputContext,
        MacosIme, MouseDownAction,
    };

    #[derive(Debug, Default)]
    struct Harness {
        ime: MacosIme,
        marked: String,
        input_source: String,
        active_input_source: String,
        events: Vec<String>,
    }

    impl Harness {
        fn has_marked(&self) -> bool {
            !self.marked.is_empty()
        }

        fn set_input_source(&mut self, source: &str) {
            self.active_input_source = source.to_owned();
        }

        fn set_marked_text(&mut self, text: &str) {
            self.marked = text.to_owned();
            if self.ime.set_marked_text(self.has_marked()) {
                self.input_source = self.active_input_source.clone();
                self.events.push("enabled".to_owned());
            }
            self.events.push(format!("preedit:{text}"));
        }

        fn unmark_text(&mut self) {
            self.marked.clear();
            self.events.push("preedit:".to_owned());
            let _ = self.ime.unmark_text();
        }

        fn insert_text(&mut self, text: &str) {
            match self.ime.insert_text(self.has_marked(), text) {
                InsertTextAction::CommitMarked => {
                    self.marked.clear();
                    self.events.push("preedit:".to_owned());
                    self.events.push(format!("commit:{text}"));
                },
                InsertTextAction::CommitDirect => {
                    self.events.push(format!("commit:{text}"));
                },
                InsertTextAction::None => {},
            }
        }

        fn do_command(&mut self, is_noop: bool) {
            let recorded = self.ime.do_command_by_selector(self.has_marked(), is_noop);
            assert_eq!(recorded, !is_noop);
        }

        fn do_command_recorded(&mut self, is_noop: bool) -> bool {
            self.ime.do_command_by_selector(self.has_marked(), is_noop)
        }

        fn key_down(&mut self, label: &str, interpret: impl FnOnce(&mut Self)) {
            if self.input_source != self.active_input_source && self.ime.is_enabled() {
                let has_marked = self.has_marked();
                if self.ime.on_input_source_changed(has_marked) {
                    self.input_source = self.active_input_source.clone();
                    self.events.push("disabled".to_owned());
                }
            }
            let old = self.ime.begin_key_down();
            interpret(self);
            if self.ime.state() == ImeState::Committed {
                self.marked.clear();
            }
            if self.ime.finish_key_down(old) {
                self.events.push(format!("key_down:{label}"));
            }
        }

        fn key_up(&mut self, label: &str) {
            if self.ime.should_emit_key_up() {
                self.events.push(format!("key_up:{label}"));
            }
        }
    }

    #[test]
    fn telex_space_after_commit_with_unmark_forwards_space() {
        let mut h = Harness::default();
        h.key_down("j", |h| h.set_marked_text("việt"));
        h.key_up("j");
        h.events.clear();

        // Telex commits the marked word, clears marked text, and AppKit delivers Space via a
        // second `insertText:`.
        h.key_down("Space", |h| {
            h.insert_text("việt");
            assert!(!h.has_marked(), "insertText: must clear marked text immediately");
            h.unmark_text();
            h.insert_text(" ");
        });
        h.key_up("Space");

        assert_eq!(
            h.events,
            vec!["preedit:", "commit:việt", "preedit:", "key_down:Space", "key_up:Space"]
        );
        assert_eq!(h.ime.state(), ImeState::Ground);
    }

    #[test]
    fn telex_space_after_commit_without_unmark_forwards_space() {
        let mut h = Harness::default();
        h.key_down("j", |h| h.set_marked_text("việt"));
        h.events.clear();

        // Telex commits the marked word and AppKit immediately calls `insertText(" ")` with no
        // intervening `unmarkText`.
        h.key_down("Space", |h| {
            h.insert_text("việt");
            h.insert_text(" ");
        });
        h.key_up("Space");

        assert_eq!(h.events, vec!["preedit:", "commit:việt", "key_down:Space", "key_up:Space"]);
    }

    #[test]
    fn telex_commit_already_including_space_does_not_double_space() {
        let mut h = Harness::default();
        h.key_down("j", |h| h.set_marked_text("việt"));
        h.events.clear();

        // Single `insertText("việt ")` with no follow-up `insertText:` emits only the commit.
        h.key_down("Space", |h| {
            h.insert_text("việt ");
        });

        assert_eq!(h.events, vec!["preedit:", "commit:việt "]);
    }

    #[test]
    fn telex_punctuation_and_return_after_commit_forward_trigger_key() {
        let mut h = Harness::default();
        h.key_down("j", |h| h.set_marked_text("việt"));
        h.events.clear();

        h.key_down(".", |h| {
            h.insert_text("việt");
            h.set_marked_text("");
            h.insert_text(".");
        });
        assert_eq!(h.events, vec!["preedit:", "commit:việt", "preedit:", "key_down:."]);

        h.key_down("j", |h| h.set_marked_text("việt"));
        h.events.clear();

        h.key_down("Return", |h| {
            h.insert_text("việt");
            h.do_command(false);
        });
        assert_eq!(h.events, vec!["preedit:", "commit:việt", "key_down:Return"]);
    }

    #[test]
    fn chinese_pinyin_space_commit_does_not_insert_trailing_space() {
        let mut h = Harness::default();
        h.key_down("o", |h| h.set_marked_text("ni hao"));
        h.events.clear();

        // Simplified Chinese Pinyin confirms candidate #1 on Space and consumes the key:
        // `insertText("你好")` (optionally followed by empty `setMarkedText("")`), with no
        // follow-up `insertText(" ")`.
        h.key_down("Space", |h| {
            h.insert_text("你好");
            h.set_marked_text("");
        });

        assert_eq!(h.events, vec!["preedit:", "commit:你好", "preedit:"]);
        assert_eq!(h.ime.state(), ImeState::Ground);
    }

    #[test]
    fn chinese_pinyin_number_and_japanese_return_commits_do_not_forward_key() {
        let mut h = Harness::default();
        h.key_down("o", |h| h.set_marked_text("ni hao"));
        h.events.clear();

        h.key_down("1", |h| {
            h.insert_text("你好");
        });
        assert_eq!(h.events, vec!["preedit:", "commit:你好"]);

        // Japanese Hiragana converts on Space (still Preedit) and confirms on Return (no newline).
        h.key_down("n", |h| h.set_marked_text("にほん"));
        h.events.clear();
        h.key_down("Space", |h| h.set_marked_text("日本"));
        h.key_up("Space");
        assert_eq!(h.events, vec!["preedit:日本"]);
        assert_eq!(h.ime.state(), ImeState::Preedit);

        h.events.clear();
        h.key_down("Return", |h| h.insert_text("日本"));
        assert_eq!(h.events, vec!["preedit:", "commit:日本"]);
        assert_eq!(h.ime.state(), ImeState::Ground);
    }

    #[test]
    fn japanese_escape_cancels_preedit_without_forwarding_escape() {
        let mut h = Harness::default();
        h.key_down("n", |h| h.set_marked_text("にほん"));
        h.events.clear();

        h.key_down("Escape", |h| h.set_marked_text(""));
        assert_eq!(h.events, vec!["preedit:"]);
        assert_eq!(h.ime.state(), ImeState::Ground);
    }

    #[test]
    fn korean_idle_space_emits_single_space_even_with_trailing_clear() {
        let mut h = Harness::default();
        // Enter Ground state (IME previously used).
        h.key_down("a", |h| h.set_marked_text("ㅁ"));
        h.key_down("Return", |h| h.insert_text("ㅁ"));
        assert_eq!(h.ime.state(), ImeState::Ground);
        h.events.clear();

        // Korean IME pressing Space with no composition: `setMarkedText(" ")` -> `insertText(" ")`
        // -> optional `setMarkedText("")`. Must not also emit `KeyboardInput(Space)`.
        h.key_down("Space", |h| {
            h.set_marked_text(" ");
            h.insert_text(" ");
            h.set_marked_text("");
        });
        assert_eq!(h.events, vec!["preedit: ", "preedit:", "commit: ", "preedit:"]);
    }

    #[test]
    fn korean_punctuation_and_syllable_handoff_work() {
        let mut h = Harness::default();
        h.key_down("d", |h| h.set_marked_text("강"));
        h.events.clear();

        // Korean syllable + '.': commits syllable, clears preedit, then AppKit delivers '.'.
        h.key_down(".", |h| {
            h.set_marked_text("강");
            h.insert_text("강");
            h.set_marked_text("");
            h.insert_text(".");
        });
        assert_eq!(
            h.events,
            vec!["preedit:강", "preedit:", "commit:강", "preedit:", "key_down:."]
        );

        // Syllable boundary: commits "ㄴ" and starts composing "ㄷ" in the same `keyDown:`.
        h.key_down("s", |h| h.set_marked_text("ㄴ"));
        h.events.clear();
        h.key_down("e", |h| {
            h.set_marked_text("ㄴ");
            h.insert_text("ㄴ");
            h.set_marked_text("");
            h.set_marked_text("ㄷ");
        });
        h.key_up("e");
        assert_eq!(
            h.events,
            vec!["preedit:ㄴ", "preedit:", "commit:ㄴ", "preedit:", "preedit:ㄷ"]
        );
        assert_eq!(h.ime.state(), ImeState::Preedit);
    }

    #[test]
    fn dead_key_space_and_fallback_and_noop_guards() {
        let mut h = Harness::default();
        h.key_down("Opt+E", |h| h.set_marked_text("´"));
        h.events.clear();

        // Dead key + Space commits standalone accent without inserting a trailing space.
        h.key_down("Space", |h| h.insert_text("´"));
        assert_eq!(h.events, vec!["preedit:", "commit:´"]);

        // Dead key + non-combining key committing via two `insertText:` calls forwards the key.
        h.key_down("Opt+E", |h| h.set_marked_text("´"));
        h.events.clear();
        h.key_down("x", |h| {
            h.insert_text("´");
            h.insert_text("x");
        });
        assert_eq!(h.events, vec!["preedit:", "commit:´", "key_down:x"]);

        // `noop:` selector right after commit is ignored; in Ground/Disabled it still forwards.
        h.key_down("j", |h| h.set_marked_text("việt"));
        h.events.clear();
        h.key_down("Return", |h| {
            h.insert_text("việt");
            h.do_command(true);
        });
        assert_eq!(h.events, vec!["preedit:", "commit:việt"]);

        h.events.clear();
        h.key_down("Cmd+A", |h| h.do_command(true));
        assert_eq!(h.events, vec!["key_down:Cmd+A"]);

        // Empty or control follow-up `insertText:` after commit does not forward.
        h.key_down("j", |h| h.set_marked_text("việt"));
        h.events.clear();
        h.key_down("Return", |h| {
            h.insert_text("việt");
            h.insert_text("");
            h.insert_text("\r");
        });
        assert_eq!(h.events, vec!["preedit:", "commit:việt"]);

        // Plain typing in Ground and Disabled continues to forward `KeyboardInput`.
        h.events.clear();
        h.key_down("a", |h| h.insert_text("a"));
        h.key_up("a");
        assert_eq!(h.events, vec!["key_down:a", "key_up:a"]);

        assert!(h.ime.disable());
        assert!(!h.ime.disable());
        h.events.clear();
        h.key_down("b", |h| h.insert_text("b"));
        h.key_up("b");
        assert_eq!(h.events, vec!["key_down:b", "key_up:b"]);
    }

    #[test]
    fn input_source_change_during_marked_text_keeps_conversion_commit_alive() {
        let mut h = Harness::default();
        h.set_input_source("com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese");
        h.key_down("n", |h| h.set_marked_text("にほん"));
        h.key_up("n");
        assert_eq!(h.events, vec!["enabled", "preedit:にほん"]);
        assert_eq!(h.ime.state(), ImeState::Preedit);
        h.events.clear();

        // Input source changes while marked text is still active (e.g. Japanese conversion or
        // switching to ABC). Marked text stays enabled through conversion and commit.
        h.set_input_source("com.apple.keylayout.ABC");
        h.key_down("Space", |h| h.set_marked_text("日本"));
        h.key_up("Space");
        assert_eq!(h.events, vec!["preedit:日本"]);
        assert_eq!(h.ime.state(), ImeState::Preedit);
        h.events.clear();

        h.key_down("Return", |h| h.insert_text("日本"));
        assert_eq!(h.events, vec!["preedit:", "commit:日本"]);
        assert!(!h.has_marked());
        assert_eq!(h.ime.state(), ImeState::Ground);
        h.events.clear();

        // Once marked text is gone, the next key processes the input-source change and disables
        // IME before forwarding normal Latin input.
        h.key_down("a", |h| h.insert_text("a"));
        h.key_up("a");
        assert_eq!(h.events, vec!["disabled", "key_down:a", "key_up:a"]);
        assert_eq!(h.input_source, "com.apple.keylayout.ABC");
        assert_eq!(h.ime.state(), ImeState::Disabled);
    }

    #[test]
    fn input_source_change_between_imes_re_enables_after_marked_text_commits() {
        let mut h = Harness::default();
        h.set_input_source("com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese");
        h.key_down("n", |h| h.set_marked_text("にほん"));
        h.events.clear();

        h.set_input_source("com.apple.inputmethod.SCIM.ITABC");
        h.key_down("Return", |h| h.insert_text("日本"));
        assert_eq!(h.events, vec!["preedit:", "commit:日本"]);
        h.events.clear();

        // Next key under the new IME disables the old session and immediately enables the new one.
        h.key_down("n", |h| h.set_marked_text("n"));
        assert_eq!(h.events, vec!["disabled", "enabled", "preedit:n"]);
        assert_eq!(h.input_source, "com.apple.inputmethod.SCIM.ITABC");
        assert_eq!(h.ime.state(), ImeState::Preedit);
    }

    #[test]
    fn input_source_change_without_marked_text_or_after_cancel_and_external_commit() {
        let mut h = Harness::default();
        h.set_input_source("com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese");
        h.key_down("n", |h| h.set_marked_text("にほん"));
        h.key_down("Return", |h| h.insert_text("日本"));
        assert_eq!(h.ime.state(), ImeState::Ground);
        assert!(!h.has_marked());
        h.events.clear();

        // In Ground with no marked text, an input-source change disables IME immediately.
        h.set_input_source("com.apple.keylayout.ABC");
        h.key_down("a", |h| h.insert_text("a"));
        h.key_up("a");
        assert_eq!(h.events, vec!["disabled", "key_down:a", "key_up:a"]);
        assert_eq!(h.ime.state(), ImeState::Disabled);

        // Input source changes while marked text is active, then Escape cancels via unmarkText.
        h.set_input_source("com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese");
        h.key_down("k", |h| h.set_marked_text("か"));
        h.events.clear();
        h.set_input_source("com.apple.keylayout.ABC");
        h.key_down("Escape", |h| h.unmark_text());
        assert_eq!(h.events, vec!["preedit:"]);
        assert_eq!(h.ime.state(), ImeState::Ground);
        h.events.clear();

        h.key_down("x", |h| h.insert_text("x"));
        assert_eq!(h.events, vec!["disabled", "key_down:x"]);

        // External insertText: commit outside keyDown: clears marked text and returns to Ground;
        // next key disables IME.
        h.set_input_source("com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese");
        h.key_down("k", |h| h.set_marked_text("か"));
        h.events.clear();
        h.set_input_source("com.apple.keylayout.ABC");
        h.insert_text("蚊");
        assert_eq!(h.events, vec!["preedit:", "commit:蚊"]);
        assert_eq!(h.ime.state(), ImeState::Ground);
        assert!(!h.has_marked());
        h.events.clear();

        h.key_down("y", |h| h.insert_text("y"));
        assert_eq!(h.events, vec!["disabled", "key_down:y"]);
        assert_eq!(h.ime.state(), ImeState::Disabled);
    }

    #[test]
    fn input_source_change_with_followup_key_or_transient_revert() {
        let mut h = Harness::default();
        h.set_input_source("com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese");
        h.key_down("n", |h| h.set_marked_text("にほん"));
        h.events.clear();

        // Transient change during conversion that reverts before the next key causes no disable.
        h.set_input_source("com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese.Katakana");
        h.key_down("Return", |h| h.insert_text("日本"));
        assert_eq!(h.events, vec!["preedit:", "commit:日本"]);
        h.events.clear();

        h.set_input_source("com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese");
        h.key_down("k", |h| h.set_marked_text("か"));
        assert_eq!(h.events, vec!["preedit:か"]);
        h.events.clear();

        // Commit + follow-up character on the same keyDown: while input source changed commits
        // marked text, forwards the follow-up key, and disables IME on the next key.
        h.set_input_source("com.apple.keylayout.ABC");
        h.key_down("Space", |h| {
            h.insert_text("蚊");
            h.insert_text(" ");
        });
        assert_eq!(h.events, vec!["preedit:", "commit:蚊", "key_down:Space"]);
        h.events.clear();

        h.key_down("z", |h| h.insert_text("z"));
        assert_eq!(h.events, vec!["disabled", "key_down:z"]);
    }

    #[test]
    fn external_insert_without_marked_text_commits_emoji_and_keeps_next_key_normal() {
        let mut h = Harness::default();
        assert_eq!(h.ime.state(), ImeState::Disabled);

        // Emoji & Symbols picker calls insertText: outside keyDown: with no marked text.
        // Cover single-scalar emoji, skin-tone modifier, VS16 sequence, ZWJ family, flag tags,
        // and non-emoji symbols.
        for sample in ["👍", "👍🏽", "❤️", "👨‍👩‍👧", "🏴󠁧󠁢󠁥󠁮󠁧󠁿", "⌘", "→"] {
            h.events.clear();
            h.insert_text(sample);
            assert_eq!(h.events, vec![format!("commit:{sample}")], "sample {sample:?}");
            assert_eq!(h.ime.state(), ImeState::Disabled);
        }

        // Empty and control strings outside keyDown: are ignored and emit nothing.
        h.events.clear();
        for ignored in ["", "\r", "\n", "\t", "\u{1b}", "\u{7f}", "\0", "👍\n"] {
            assert_eq!(h.ime.insert_text(false, ignored), InsertTextAction::None, "{ignored:?}");
        }
        assert!(h.events.is_empty());

        // Plain typing immediately after a picker insert still arrives once as KeyboardInput
        // (never double-committed and never swallowed), with its matching keyUp.
        h.key_down("a", |h| h.insert_text("a"));
        h.key_up("a");
        assert_eq!(h.events, vec!["key_down:a", "key_up:a"]);
        assert_eq!(h.ime.state(), ImeState::Disabled);

        // Dead keys and CJK composition still work normally after picker inserts, and picking
        // another emoji in Ground leaves Ground intact without disturbing the next key.
        h.events.clear();
        h.key_down("Opt+E", |h| h.set_marked_text("´"));
        h.key_down("e", |h| h.insert_text("é"));
        h.key_up("e");
        assert_eq!(h.events, vec!["enabled", "preedit:´", "preedit:", "commit:é", "key_up:e"]);
        assert_eq!(h.ime.state(), ImeState::Ground);

        h.events.clear();
        h.insert_text("👍");
        assert_eq!(h.events, vec!["commit:👍"]);
        assert_eq!(h.ime.state(), ImeState::Ground);

        h.events.clear();
        h.key_down("b", |h| h.insert_text("b"));
        h.key_up("b");
        assert_eq!(h.events, vec!["key_down:b", "key_up:b"]);
    }

    #[test]
    fn external_commit_with_marked_text_and_in_key_down_insert_behave_cleanly() {
        let mut h = Harness::default();

        // Inside keyDown:, insertText: without marked text must never direct-commit (otherwise
        // normal keys would commit twice: once via Ime::Commit and once via KeyboardInput).
        h.key_down("a", |h| {
            assert_eq!(h.ime.insert_text(false, "a"), InsertTextAction::None);
            assert_eq!(h.ime.insert_text(false, "👍"), InsertTextAction::None);
        });
        assert_eq!(h.events, vec!["key_down:a"]);

        // External insertText: while marked text is active (e.g. clicking an emoji or candidate
        // without changing input source) commits marked text, returns to Ground, and must not
        // swallow the very next keyDown:.
        h.events.clear();
        h.key_down("Opt+E", |h| h.set_marked_text("´"));
        h.events.clear();
        h.insert_text("👍");
        assert_eq!(h.events, vec!["preedit:", "commit:👍"]);
        assert!(!h.has_marked());
        assert_eq!(h.ime.state(), ImeState::Ground);

        h.events.clear();
        h.key_down("x", |h| h.insert_text("x"));
        h.key_up("x");
        assert_eq!(h.events, vec!["key_down:x", "key_up:x"]);
    }

    #[test]
    fn lazy_input_context_stays_uncreated_until_ime_is_allowed_and_active() {
        let mut ctx = LazyInputContext::default();
        assert!(!ctx.is_created());
        assert_eq!(ctx.state, InputContextState::Uncreated);

        // At window creation (`makeKeyAndOrderFront:`), IME is disallowed and nothing is marked:
        // `-[WinitView inputContext]` returns `nil` so AppKit does not start text input /
        // Writing Tools before any text field has focus.
        assert!(!ctx.should_expose(false, false));
        // Disabling IME while uncreated does not materialize the context.
        assert_eq!(ctx.on_ime_allowed_changed(false, true), InputContextAction::None);
        assert_eq!(ctx.on_ime_allowed_changed(false, false), InputContextAction::None);

        // Enabling IME on an unfocused or inactive window exposes `inputContext` when AppKit asks
        // on activation, without eagerly creating or activating it while unfocused.
        assert!(ctx.should_expose(true, false));
        assert_eq!(ctx.on_ime_allowed_changed(true, false), InputContextAction::None);
        assert!(!ctx.is_created());

        // Enabling IME while this view is the key window's active first responder lazily creates
        // and activates the context.
        assert_eq!(ctx.on_ime_allowed_changed(true, true), InputContextAction::Activate);
        ctx.mark_created();
        assert!(ctx.is_created());

        // Active marked text keeps `inputContext` exposed even if `ime_allowed` is cleared first,
        // so `discardMarkedText` can still clean up composition.
        assert!(ctx.should_expose(false, true));
        assert!(!ctx.should_expose(false, false));

        // Disabling IME after creation deactivates the context if it is still current.
        assert_eq!(
            ctx.on_ime_allowed_changed(false, true),
            InputContextAction::DeactivateIfCurrent
        );
        assert_eq!(
            ctx.on_ime_allowed_changed(false, false),
            InputContextAction::DeactivateIfCurrent
        );

        // Re-enabling IME while active reuses the cached context and activates it again.
        assert_eq!(ctx.on_ime_allowed_changed(true, true), InputContextAction::Activate);
    }

    #[test]
    fn mouse_down_commits_and_clears_marked_text_across_all_input_context_outcomes() {
        // 1. No marked text: no-op so lazy NSTextInputContext stays untouched.
        let mut h = Harness::default();
        assert!(!h.ime.begin_mouse_down(false));
        assert_eq!(h.ime.finish_mouse_down(false, ""), MouseDownAction::None);

        // 2. handleEvent: commits via insertText: (CommitMarked): no duplicate commit.
        h.set_marked_text("か");
        h.events.clear();
        assert!(h.ime.begin_mouse_down(h.has_marked()));
        let action = h.ime.insert_text(h.has_marked(), "家");
        assert_eq!(action, InsertTextAction::CommitMarked);
        h.marked.clear();
        assert_eq!(h.ime.finish_mouse_down(h.has_marked(), "か"), MouseDownAction::None);
        assert_eq!(h.ime.state(), ImeState::Ground);
        assert!(h.ime.should_emit_key_up());

        // 3. handleEvent: calls unmarkText then insertText: (CommitDirect): no duplicate commit.
        h.set_marked_text("にほん");
        assert!(h.ime.begin_mouse_down(h.has_marked()));
        h.marked.clear();
        assert!(h.ime.unmark_text());
        assert_eq!(h.ime.insert_text(h.has_marked(), "日本"), InsertTextAction::CommitDirect);
        assert_eq!(h.ime.finish_mouse_down(h.has_marked(), "にほん"), MouseDownAction::None);
        assert_eq!(h.ime.state(), ImeState::Ground);

        // 4. handleEvent: or discardMarkedText calls unmarkText without insertText::
        //    CommitUnmarked preserves the pre-flush composition as text instead of dropping it.
        h.set_marked_text("か");
        assert!(h.ime.begin_mouse_down(h.has_marked()));
        h.marked.clear();
        assert!(h.ime.unmark_text());
        assert_eq!(h.ime.finish_mouse_down(h.has_marked(), "か"), MouseDownAction::CommitUnmarked);
        assert_eq!(h.ime.state(), ImeState::Ground);

        // 5. handleEvent: and discardMarkedText leave marked text open (dead key / right-click /
        //    characterIndexForPoint returning 0): ClearAndCommit drops mark, returns to Ground,
        //    and commits the remaining text.
        h.set_marked_text("´");
        assert!(h.ime.begin_mouse_down(h.has_marked()));
        assert_eq!(h.ime.finish_mouse_down(h.has_marked(), "´"), MouseDownAction::ClearAndCommit);
        h.marked.clear();
        assert_eq!(h.ime.state(), ImeState::Ground);
        assert!(h.ime.should_emit_key_up());

        // 6. Control-only marked text is cleared without emitting a bogus commit.
        h.set_marked_text("\u{001b}");
        assert!(h.ime.begin_mouse_down(h.has_marked()));
        assert_eq!(
            h.ime.finish_mouse_down(h.has_marked(), "\u{001b}"),
            MouseDownAction::ClearOnly
        );
        h.marked.clear();
        assert_eq!(h.ime.state(), ImeState::Ground);

        // 7. Re-entrant disable() during handleEvent: returns None (never commits after Disabled).
        h.set_marked_text("か");
        assert!(h.ime.begin_mouse_down(h.has_marked()));
        h.marked.clear();
        assert!(h.ime.disable());
        assert_eq!(h.ime.finish_mouse_down(false, "か"), MouseDownAction::None);
        assert_eq!(h.ime.state(), ImeState::Disabled);
    }

    #[test]
    fn do_command_by_selector_records_only_non_noop_selectors_inside_key_down() {
        let mut h = Harness::default();

        // Outside keyDown: (Idle) must not record selectors.
        assert!(!h.do_command_recorded(false));
        assert!(!h.do_command_recorded(true));

        // Inside keyDown:, non-noop DefaultKeyBinding.dict selectors record and forward the key,
        // including multi-selector arrays, while noop: is ignored.
        h.key_down("Opt+F", |h| {
            assert!(h.do_command_recorded(false));
            assert!(h.do_command_recorded(false));
            assert!(!h.do_command_recorded(true));
        });
        assert_eq!(h.events, vec!["key_down:Opt+F"]);

        // After a marked-text commit in the same keyDown:, noop: does not record or forward,
        // while a real selector (e.g. insertNewline:) records and forwards.
        h.events.clear();
        h.key_down("o", |h| h.set_marked_text("ni"));
        h.events.clear();
        h.key_down("Space", |h| {
            h.insert_text("你");
            assert!(!h.do_command_recorded(true));
        });
        assert_eq!(h.events, vec!["preedit:", "commit:你"]);

        h.events.clear();
        h.key_down("j", |h| h.set_marked_text("việt"));
        h.events.clear();
        h.key_down("Return", |h| {
            h.insert_text("việt");
            assert!(h.do_command_recorded(false));
        });
        assert_eq!(h.events, vec!["preedit:", "commit:việt", "key_down:Return"]);
    }
}
