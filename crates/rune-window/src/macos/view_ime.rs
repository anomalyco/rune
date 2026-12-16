//! macOS `NSTextInputClient` protocol implementation and explicit IME state machines on `RuneView`.

#![allow(unsafe_code)]

use std::ops::Range;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, msg_send, sel};
use objc2_app_kit::{
    NSEvent, NSEventModifierFlags, NSEventType, NSTextInputClient, NSTextInputContext, NSView,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSAttributedStringKey, NSCopying, NSMutableAttributedString,
    NSNotFound, NSPoint, NSRange, NSRect, NSSize, NSString, NSUInteger, ns_string,
};

use super::DEVICE_ID;
use super::hooks::{
    ActiveDirectKeyDown, KeyEventMetadata, option_as_alt_matches, should_direct_commit,
};
use super::keyboard::{create_key_event, replace_event};
use super::view::RuneView;
use crate::event::{Ime, WindowEvent};
use crate::keyboard::SmolStr;
use crate::platform::macos::MacosImeDocument;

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
}

/// Explicit macOS `NSTextInputClient` / `keyDown:` IME state machine.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct MacosIme {
    state: ImeState,
    key_down_phase: KeyDownPhase,
    mouse_down_phase: MouseDownPhase,
    forward_key_to_app: bool,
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

    pub(crate) fn disable(&mut self) -> bool {
        let was_enabled = self.is_enabled();
        self.state = ImeState::Disabled;
        self.key_down_phase = KeyDownPhase::Idle;
        self.mouse_down_phase = MouseDownPhase::Idle;
        self.forward_key_to_app = false;
        was_enabled
    }

    pub(crate) fn on_input_source_changed(&mut self, has_marked_text: bool) -> bool {
        if self.is_enabled() && !has_marked_text {
            self.disable();
            true
        } else {
            false
        }
    }

    pub(crate) fn begin_key_down(&mut self) -> ImeState {
        self.key_down_phase = KeyDownPhase::Active;
        self.forward_key_to_app = false;
        self.state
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

    pub(crate) fn unmark_text(&mut self) -> bool {
        if self.is_enabled() {
            self.state = ImeState::Ground;
            true
        } else {
            false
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

        if self.key_down_phase == KeyDownPhase::Committed && !text.is_empty() && !has_control {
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
        }

        if has_marked_text && self.state == ImeState::Preedit {
            self.state = ImeState::Ground;
        }
        record
    }

    pub(crate) fn finish_key_down(&mut self, old_state: ImeState) -> bool {
        let committed_in_key_down = self.key_down_phase == KeyDownPhase::Committed;
        self.key_down_phase = KeyDownPhase::Idle;
        let forward = self.forward_key_to_app;
        self.forward_key_to_app = false;

        let had_ime_input = match self.state {
            ImeState::Committed => {
                self.state = ImeState::Ground;
                true
            }
            ImeState::Preedit => true,
            _ => committed_in_key_down || old_state != self.state,
        };

        !had_ime_input || forward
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

/// Converts UTF-16 code unit offset `utf16` into a UTF-8 byte offset within `text`.
pub(crate) fn byte_of(text: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (idx, ch) in text.char_indices() {
        if units >= utf16 {
            return idx;
        }
        units += ch.len_utf16();
    }
    text.len()
}

/// Converts UTF-8 byte offset `byte` within `text` into UTF-16 code units, clamping to a valid
/// UTF-8 character boundary so arbitrary caller offsets never panic.
pub(crate) fn utf16_of(text: &str, byte: usize) -> usize {
    let clamped = text.floor_char_boundary(byte.min(text.len()));
    text[..clamped].encode_utf16().count()
}

/// Extracts marked-text clause byte ranges and target-clause flags from an `NSAttributedString`.
fn marked_clauses(string: &NSAttributedString) -> Vec<(Range<usize>, bool)> {
    let text = string.string();
    let utf8 = text.to_string();
    let len = text.length();
    let segment = ns_string!("NSMarkedClauseSegment");
    let underline = ns_string!("NSUnderline");
    let attribute =
        |key: &NSString, at: NSUInteger, range: &mut NSRange| -> Option<Retained<AnyObject>> {
            // SAFETY: `at < len` is validated by caller; `range` is a valid out-parameter.
            unsafe {
                msg_send![string, attribute: key, atIndex: at, effectiveRange: range as *mut NSRange]
            }
        };

    let mut probe = NSRange::new(0, 0);
    let by = if len > 0 && attribute(segment, 0, &mut probe).is_some() {
        segment
    } else {
        underline
    };

    let mut out = Vec::new();
    let mut at = 0;
    while at < len {
        let mut run = NSRange::new(0, 0);
        let _ = attribute(by, at, &mut run);
        let end = (run.location + run.length).clamp(at + 1, len);
        let mut ignored = NSRange::new(0, 0);
        let style: isize = attribute(underline, at, &mut ignored).map_or(0, |v| {
            // SAFETY: `NSUnderline` attribute value is an `NSNumber` responding to `integerValue`.
            unsafe { msg_send![&*v, integerValue] }
        });
        out.push((byte_of(&utf8, at)..byte_of(&utf8, end), style & 0xF >= 2));
        at = end;
    }
    out
}

impl RuneView {
    pub(crate) fn ime_has_marked_text(&self) -> bool {
        self.ivars().marked_text.borrow().length() > 0
    }

    pub(crate) fn ime_marked_range(&self) -> NSRange {
        let length = self.ivars().marked_text.borrow().length();
        if length > 0 {
            NSRange::new(0, length)
        } else {
            NSRange::new(NSNotFound as NSUInteger, 0)
        }
    }

    pub(crate) fn set_ime_document(&self, doc: Option<MacosImeDocument>) {
        if doc.is_none() {
            self.ivars().ime_replacement.set(None);
        }
        *self.ivars().ime_document.borrow_mut() = doc;
    }

    pub(crate) fn take_ime_clauses(&self, preedit: &str) -> Vec<(Range<usize>, bool)> {
        let mut slot = self.ivars().ime_clauses.borrow_mut();
        match slot.take() {
            Some((text, clauses)) if text == preedit => clauses,
            _ => Vec::new(),
        }
    }

    pub(crate) fn take_ime_replacement(&self) -> Option<Range<usize>> {
        self.ivars().ime_replacement.take()
    }

    pub(crate) fn take_direct_commit(&self) -> Option<String> {
        self.ivars().key_meta.borrow_mut().take_direct_commit()
    }

    pub(crate) fn take_key_commands(&self) -> Vec<String> {
        self.ivars().key_meta.borrow_mut().take_key_commands()
    }

    pub(crate) fn discard_marked_text(&self) -> bool {
        *self.ivars().ime_clauses.borrow_mut() = None;
        self.ivars().ime_replacement.set(None);
        if !self.ime_has_marked_text() {
            return false;
        }
        if let Some(ctx) = self.existing_input_context() {
            ctx.discardMarkedText();
            true
        } else {
            false
        }
    }

    fn record_ime_replacement(&self, replacement_range: NSRange) {
        if replacement_range.location == NSNotFound as NSUInteger {
            return;
        }
        if let Some(doc) = self.ivars().ime_document.borrow().as_ref() {
            let a = byte_of(&doc.text, replacement_range.location);
            let b = byte_of(
                &doc.text,
                replacement_range.location.saturating_add(replacement_range.length),
            );
            if let (Some(start), Some(end)) =
                (doc.start_offset.checked_add(a), doc.start_offset.checked_add(b))
            {
                self.ivars().ime_replacement.set(Some(start..end));
            }
        }
    }

    pub(crate) fn ime_selected_range(&self) -> NSRange {
        if self.ivars().marked_text.borrow().length() == 0
            && let Some(doc) = self.ivars().ime_document.borrow().as_ref()
        {
            let start = utf16_of(&doc.text, doc.selection.start);
            let end = utf16_of(&doc.text, doc.selection.end);
            return NSRange::new(start, end.saturating_sub(start));
        }
        NSRange::new(NSNotFound as NSUInteger, 0)
    }

    pub(crate) fn ime_set_marked_text(
        &self,
        string: &AnyObject,
        selected_range: NSRange,
        replacement_range: NSRange,
    ) {
        self.record_ime_replacement(replacement_range);

        let (marked_text, ns_string) =
            if let Some(attr) = string.downcast_ref::<NSAttributedString>() {
                let clauses = marked_clauses(attr);
                *self.ivars().ime_clauses.borrow_mut() = Some((attr.string().to_string(), clauses));
                (NSMutableAttributedString::from_attributed_nsstring(attr), attr.string())
            } else if let Some(plain) = string.downcast_ref::<NSString>() {
                (NSMutableAttributedString::from_nsstring(plain), plain.copy())
            } else {
                return;
            };

        *self.ivars().marked_text.borrow_mut() = marked_text;

        let has_marked = self.hasMarkedText();
        if self.with_ime(|ime| ime.set_marked_text(has_marked)) {
            let source = self.current_input_source();
            *self.ivars().input_source.borrow_mut() = source;
            self.queue_event(WindowEvent::Ime(Ime::Enabled));
        }

        let cursor_range = if ns_string.is_empty() {
            None
        } else {
            let len = ns_string.length();
            let location = selected_range.location.min(len);
            let end = selected_range.end().min(len);
            let sub_a = ns_string.substringToIndex(location);
            let sub_b = ns_string.substringToIndex(end);
            Some((sub_a.len(), sub_b.len()))
        };

        self.queue_event(WindowEvent::Ime(Ime::Preedit(ns_string.to_string(), cursor_range)));
    }

    pub(crate) fn ime_unmark_text(&self) {
        *self.ivars().marked_text.borrow_mut() = NSMutableAttributedString::new();
        *self.ivars().ime_clauses.borrow_mut() = None;
        self.ivars().ime_replacement.set(None);
        if let Some(ctx) = self.existing_input_context() {
            ctx.discardMarkedText();
        }
        self.queue_event(WindowEvent::Ime(Ime::Preedit(String::new(), None)));
        let _ = self.with_ime(MacosIme::unmark_text);
    }

    pub(crate) fn ime_valid_attributes(&self) -> Retained<NSArray<NSAttributedStringKey>> {
        NSArray::from_slice(&[ns_string!("NSUnderline"), ns_string!("NSMarkedClauseSegment")])
    }

    pub(crate) fn ime_attributed_substring(
        &self,
        range: NSRange,
        actual_range: *mut NSRange,
    ) -> Option<Retained<NSAttributedString>> {
        let doc = self.ivars().ime_document.borrow();
        let text = &doc.as_ref()?.text;
        let a = byte_of(text, range.location);
        let b = byte_of(text, range.location.saturating_add(range.length));
        if a >= b {
            return None;
        }
        if !actual_range.is_null() {
            let ua = utf16_of(text, a);
            let ub = utf16_of(text, b);
            // SAFETY: `actual_range` is AppKit's non-null out-parameter.
            unsafe { *actual_range = NSRange::new(ua, ub.saturating_sub(ua)) };
        }
        Some(NSAttributedString::from_nsstring(&NSString::from_str(&text[a..b])))
    }

    pub(crate) fn ime_first_rect(&self) -> NSRect {
        let rect = NSRect::new(self.ivars().ime_position.get(), self.ivars().ime_size.get());
        let win_rect = self.convertRect_toView(rect, None);
        if let Some(host) = NSView::window(self) {
            host.convertRectToScreen(win_rect)
        } else {
            self.window().convertRectToScreen(win_rect)
        }
    }

    pub(crate) fn ime_insert_text(&self, string: &AnyObject, replacement_range: NSRange) {
        let text_str = if let Some(attr) = string.downcast_ref::<NSAttributedString>() {
            attr.string().to_string()
        } else if let Some(plain) = string.downcast_ref::<NSString>() {
            plain.to_string()
        } else {
            return;
        };

        let has_marked = self.hasMarkedText();
        let action = self.with_ime(|ime| ime.insert_text(has_marked, &text_str));

        if matches!(action, InsertTextAction::CommitMarked | InsertTextAction::CommitDirect) {
            self.record_ime_replacement(replacement_range);
        }

        match action {
            InsertTextAction::CommitMarked => {
                *self.ivars().marked_text.borrow_mut() = NSMutableAttributedString::new();
                self.queue_event(WindowEvent::Ime(Ime::Preedit(String::new(), None)));
                self.queue_event(WindowEvent::Ime(Ime::Commit(text_str)));
            }
            InsertTextAction::CommitDirect => {
                self.queue_event(WindowEvent::Ime(Ime::Commit(text_str)));
            }
            InsertTextAction::None => {
                if !has_marked {
                    let recorded = {
                        let mut stack = self.ivars().active_key_down.borrow_mut();
                        if let Some(active) = stack.last_mut()
                            && should_direct_commit(active, false, &text_str)
                        {
                            match &mut active.commit {
                                Some(existing) => existing.push_str(&text_str),
                                None => active.commit = Some(text_str),
                            }
                            true
                        } else {
                            false
                        }
                    };
                    if recorded {
                        self.record_ime_replacement(replacement_range);
                    }
                }
            }
        }
    }

    pub(crate) fn ime_do_command_by_selector(&self, command: Sel) {
        let has_marked = self.hasMarkedText();
        if self.with_ime(|ime| ime.do_command_by_selector(has_marked, command == sel!(noop:))) {
            self.ivars()
                .key_commands
                .borrow_mut()
                .push(command.name().to_string_lossy().into_owned());
        }
    }

    pub(crate) fn ime_handle_key_down(&self, event: &NSEvent) {
        if self.is_ime_enabled() {
            // Query AppKit before borrowing `input_source` so re-entrant ObjC callbacks never
            // collide with an active RefCell borrow.
            let current = self.current_input_source();
            let changed = *self.ivars().input_source.borrow() != current;
            if changed {
                let has_marked = self.hasMarkedText();
                if self.with_ime(|ime| ime.on_input_source_changed(has_marked)) {
                    *self.ivars().input_source.borrow_mut() = current;
                    self.queue_event(WindowEvent::Ime(Ime::Disabled));
                }
            }
        }

        let old_ime_state = self.with_ime(MacosIme::begin_key_down);
        self.ivars().key_commands.borrow_mut().clear();

        let ns_to_smol = |s: objc2::rc::Retained<NSString>| {
            objc2::rc::autoreleasepool(|pool| {
                // SAFETY: `pool` is the innermost active autorelease pool for this closure and
                // the borrowed `&str` is copied into `SmolStr` before `pool` drains.
                SmolStr::new(unsafe { s.to_str(pool) })
            })
        };
        let pushed_direct = if event.r#type() == NSEventType::KeyDown {
            let flags = event.modifierFlags();
            let alt = flags.contains(NSEventModifierFlags::Option);
            self.ivars().active_key_down.borrow_mut().push(ActiveDirectKeyDown {
                chars: event.characters().map(ns_to_smol),
                chars_ignoring_mods: event.charactersIgnoringModifiers().map(ns_to_smol),
                ctrl: flags.contains(NSEventModifierFlags::Control),
                cmd: flags.contains(NSEventModifierFlags::Command),
                alt,
                option_as_alt: option_as_alt_matches(self.option_as_alt(), alt, flags.bits()),
                commit: None,
            });
            true
        } else {
            false
        };

        struct DirectKeyDownGuard<'a>(&'a RuneView, bool);
        impl Drop for DirectKeyDownGuard<'_> {
            fn drop(&mut self) {
                if self.1 {
                    self.0.ivars().active_key_down.borrow_mut().pop();
                }
            }
        }
        let _direct_guard = DirectKeyDownGuard(self, pushed_direct);

        let event = replace_event(event, self.option_as_alt());
        if self.ivars().ime_allowed.get() {
            let events_for_nsview = NSArray::from_slice(&[&*event]);
            self.interpretKeyEvents(&events_for_nsview);
            if self.ivars().ime.get().state() == ImeState::Committed {
                *self.ivars().marked_text.borrow_mut() = NSMutableAttributedString::new();
            }
        }

        let direct_commit = if pushed_direct {
            self.ivars()
                .active_key_down
                .borrow_mut()
                .last_mut()
                .and_then(|active| active.commit.take())
        } else {
            None
        };

        self.update_modifiers(&event, false);

        let key_commands = std::mem::take(&mut *self.ivars().key_commands.borrow_mut());
        if self.with_ime(|ime| ime.finish_key_down(old_ime_state)) {
            let key_event = create_key_event(&event, true, event.isARepeat());
            self.dispatch_keyboard_event(
                WindowEvent::KeyboardInput {
                    device_id: DEVICE_ID,
                    event: key_event,
                    is_synthetic: false,
                },
                KeyEventMetadata { key_commands, direct_commit },
            );
        }
    }

    pub(crate) fn ime_handle_key_up(&self, event: &NSEvent) {
        let event = replace_event(event, self.option_as_alt());
        self.update_modifiers(&event, false);
        if self.ivars().ime.get().should_emit_key_up() {
            self.queue_event(WindowEvent::KeyboardInput {
                device_id: DEVICE_ID,
                event: create_key_event(&event, false, false),
                is_synthetic: false,
            });
        }
    }

    pub(crate) fn ime_set_allowed(&self, ime_allowed: bool) {
        if self.ivars().ime_allowed.get() == ime_allowed {
            return;
        }
        self.ivars().ime_allowed.set(ime_allowed);
        let action = self
            .ivars()
            .input_context
            .get()
            .on_ime_allowed_changed(ime_allowed, self.is_active_first_responder());

        if ime_allowed {
            if action == InputContextAction::Activate
                && let Some(ctx) = self.super_input_context()
            {
                ctx.activate();
            }
            return;
        }

        *self.ivars().marked_text.borrow_mut() = NSMutableAttributedString::new();
        *self.ivars().ime_clauses.borrow_mut() = None;
        self.ivars().ime_replacement.set(None);
        if self.with_ime(MacosIme::disable) {
            self.queue_event(WindowEvent::Ime(Ime::Disabled));
        }

        if action == InputContextAction::DeactivateIfCurrent
            && let Some(ctx) = self.existing_input_context()
        {
            let mtm = MainThreadMarker::from(self);
            if NSTextInputContext::currentInputContext(mtm).is_some_and(|cur| cur == ctx) {
                ctx.deactivate();
            }
        }
    }

    pub(crate) fn ime_set_cursor_area(&self, position: NSPoint, size: NSSize) {
        self.ivars().ime_position.set(position);
        self.ivars().ime_size.set(size);
        if let Some(ctx) = self.existing_input_context() {
            ctx.invalidateCharacterCoordinates();
        }
    }

    pub(crate) fn ime_finish_marked_text_on_mouse_down(&self, event: &NSEvent) {
        let has_marked = self.ivars().marked_text.borrow().length() > 0;
        if !self.with_ime(|ime| ime.begin_mouse_down(has_marked)) {
            return;
        }
        let mut fallback = self.ivars().marked_text.borrow().string().to_string();
        if let Some(ctx) = self.existing_input_context() {
            let _handled = ctx.handleEvent(event);
            if self.ivars().marked_text.borrow().length() > 0 {
                fallback = self.ivars().marked_text.borrow().string().to_string();
                ctx.discardMarkedText();
            }
        }
        let still_marked = self.ivars().marked_text.borrow().length() > 0;
        if still_marked {
            fallback = self.ivars().marked_text.borrow().string().to_string();
        }
        match self.with_ime(|ime| ime.finish_mouse_down(still_marked, &fallback)) {
            MouseDownAction::None => {}
            MouseDownAction::ClearOnly => {
                *self.ivars().marked_text.borrow_mut() = NSMutableAttributedString::new();
                self.queue_event(WindowEvent::Ime(Ime::Preedit(String::new(), None)));
            }
            MouseDownAction::CommitUnmarked => {
                self.queue_event(WindowEvent::Ime(Ime::Commit(fallback)));
            }
            MouseDownAction::ClearAndCommit => {
                *self.ivars().marked_text.borrow_mut() = NSMutableAttributedString::new();
                self.queue_event(WindowEvent::Ime(Ime::Preedit(String::new(), None)));
                self.queue_event(WindowEvent::Ime(Ime::Commit(fallback)));
            }
        }
    }
}