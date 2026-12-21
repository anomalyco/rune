//! macOS `NSTextInputClient` protocol implementation and explicit IME state machines on `RuneView`.

#![allow(unsafe_code)]

use std::ops::Range;
use std::ptr;

use rune_objc::app_kit::{
    NSEvent, NSEventModifierFlags, NSEventType, NSTextInputContext, NSView,
};
use rune_objc::foundation::{
    NSArray, NSAttributedString, NSMutableAttributedString, NSNotFound, NSNumber,
};
use rune_objc::{
    AnyObject, NSPoint, NSRange, NSRect, NSSize, NSString, NSUInteger, Retained, Sel, class,
    msg_send, sel,
};

use super::DEVICE_ID;
use super::hooks::{
    ActiveDirectKeyDown, KeyEventMetadata, option_as_alt_matches, should_direct_commit,
};
use super::keyboard::{create_key_event, replace_event};
use super::objc::{down_ref, is_kind_of};
use super::view::RuneView;
use crate::event::{Ime, WindowEvent};
use crate::keyboard::SmolStr;
use crate::platform::macos::{MacosImeDocument, should_handle_key_down_with_ime};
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

/// Saved per-`keyDown:` fields restored when a (possibly nested) `keyDown:` finishes or unwinds.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct KeyDownFrame {
    old_state: ImeState,
    prev_phase: KeyDownPhase,
    prev_forward: bool,
    prev_saw_callback: bool,
}

/// Explicit macOS `NSTextInputClient` / `keyDown:` IME state machine.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct MacosIme {
    state: ImeState,
    key_down_phase: KeyDownPhase,
    mouse_down_phase: MouseDownPhase,
    forward_key_to_app: bool,
    saw_insert_or_command: bool,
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
        self.saw_insert_or_command = false;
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

    pub(crate) fn should_handle_key_down_with_ime(
        &self,
        ime_allowed: bool,
        purpose: ImePurpose,
        is_repeat: bool,
        has_marked_text: bool,
    ) -> bool {
        should_handle_key_down_with_ime(
            ime_allowed,
            purpose,
            is_repeat,
            has_marked_text || self.state == ImeState::Preedit,
        )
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

pub(crate) fn compute_marked_origin(existing: Option<usize>, rep: NSRange, doc: Option<&MacosImeDocument>) -> usize {
    if rep.location != NSNotFound as NSUInteger { rep.location }
    else if let Some(origin) = existing { origin }
    else if let Some(doc) = doc { utf16_of(&doc.text, doc.selection.start) }
    else { 0 }
}

pub(crate) fn compute_marked_range(origin: Option<usize>, len: usize) -> NSRange {
    if len > 0 { NSRange::new(origin.unwrap_or(0), len) } else { NSRange::new(NSNotFound as NSUInteger, 0) }
}

pub(crate) fn compute_selected_range(
    marked_len: usize, origin: Option<usize>, marked_sel: NSRange, doc: Option<&MacosImeDocument>, ime_allowed: bool,
) -> NSRange {
    if marked_len > 0 {
        let loc = marked_sel.location.min(marked_len);
        return NSRange::new(origin.unwrap_or(0).saturating_add(loc), marked_sel.length.min(marked_len - loc));
    }
    if let Some(doc) = doc {
        let start = utf16_of(&doc.text, doc.selection.start);
        return NSRange::new(start, utf16_of(&doc.text, doc.selection.end).saturating_sub(start));
    }
    NSRange::new(if ime_allowed { 0 } else { NSNotFound as NSUInteger }, 0)
}

/// Resolves an active direct commit's paired replacement (without falling back to `shared` when
/// the active direct commit explicitly carried `None`), else consumes `shared`.
pub(crate) fn select_ime_replacement(
    active: Option<Option<Range<usize>>>,
    shared: impl FnOnce() -> Option<Range<usize>>,
) -> Option<Range<usize>> {
    active.unwrap_or_else(shared)
}

/// Extracts marked-text clause byte ranges and target-clause flags from an `NSAttributedString`.
fn marked_clauses(string: &NSAttributedString) -> Vec<(Range<usize>, bool)> {
    let text = string.string();
    let utf8 = text.to_string_utf8();
    let len = text.length();
    let segment = NSString::from_str("NSMarkedClauseSegment");
    let underline = NSString::from_str("NSUnderline");

    let mut probe = NSRange::new(0, 0);
    let by = if len > 0 && string.attribute_at_index(&segment, 0, Some(&mut probe)).is_some() {
        &segment
    } else {
        &underline
    };

    let number_cls = class!(NSNumber);
    let mut out = Vec::new();
    let mut at = 0;
    while at < len {
        let mut run = NSRange::new(0, 0);
        let _ = string.attribute_at_index(by, at, Some(&mut run));
        let end = run.location.saturating_add(run.length).clamp(at + 1, len);
        let mut ignored = NSRange::new(0, 0);
        let style = string
            .attribute_at_index(&underline, at, Some(&mut ignored))
            .and_then(|v| down_ref::<NSNumber>(&v, number_cls).map(NSNumber::integer_value))
            .unwrap_or(0);
        out.push((byte_of(&utf8, at)..byte_of(&utf8, end), style & 0xF >= 2));
        at = end;
    }
    out
}

impl RuneView {
    pub(crate) fn ime_has_marked_text(&self) -> bool {
        self.ivars().marked_text.borrow().length() > 0
    }

    fn clear_marked_text_state(&self) {
        *self.ivars().marked_text.borrow_mut() = NSMutableAttributedString::new();
        self.ivars().marked_origin.set(None);
        self.ivars().marked_selection.set(NSRange::new(0, 0));
    }

    pub(crate) fn ime_marked_range(&self) -> NSRange {
        compute_marked_range(self.ivars().marked_origin.get(), self.ivars().marked_text.borrow().length())
    }

    pub(crate) fn set_ime_document(&self, doc: Option<MacosImeDocument>) {
        if doc.is_none() {
            if self.ime_has_marked_text() {
                return;
            }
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
        let active = self.ivars().key_meta.borrow_mut().take_direct_commit_replacement();
        select_ime_replacement(active, || self.ivars().ime_replacement.take())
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
        *self.ivars().ime_document.borrow_mut() = None;
        self.ivars().marked_origin.set(None);
        self.ivars().marked_selection.set(NSRange::new(0, 0));
        if !self.ime_has_marked_text() {
            return false;
        }
        if let Some(ctx) = self.existing_input_context() {
            ctx.discard_marked_text();
            true
        } else {
            false
        }
    }

    fn resolve_ime_replacement(&self, replacement_range: NSRange) -> Option<Range<usize>> {
        if replacement_range.location == NSNotFound as NSUInteger {
            return None;
        }
        let doc = self.ivars().ime_document.borrow();
        let doc = doc.as_ref()?;
        let a = byte_of(&doc.text, replacement_range.location);
        let b = byte_of(&doc.text, replacement_range.location.saturating_add(replacement_range.length));
        Some(doc.start_offset.checked_add(a)?..doc.start_offset.checked_add(b)?)
    }

    fn record_ime_replacement(&self, replacement_range: NSRange) {
        if let Some(range) = self.resolve_ime_replacement(replacement_range) {
            self.ivars().ime_replacement.set(Some(range));
        }
    }

    pub(crate) fn ime_selected_range(&self) -> NSRange {
        compute_selected_range(
            self.ivars().marked_text.borrow().length(),
            self.ivars().marked_origin.get(),
            self.ivars().marked_selection.get(),
            self.ivars().ime_document.borrow().as_ref(),
            self.ivars().ime_allowed.get(),
        )
    }

    pub(crate) fn ime_set_marked_text(
        &self,
        string: &AnyObject,
        selected_range: NSRange,
        replacement_range: NSRange,
    ) {
        self.record_ime_replacement(replacement_range);

        let (marked_text, ns_string) =
            if let Some(attr) = down_ref::<NSAttributedString>(string, class!(NSAttributedString)) {
                let text = attr.string();
                let clauses = marked_clauses(attr);
                *self.ivars().ime_clauses.borrow_mut() = Some((text.to_string_utf8(), clauses));
                (NSMutableAttributedString::from_attributed_string(attr), text)
            } else if is_kind_of(string, class!(NSString)) {
                // SAFETY: Verified `isKindOfClass: NSString` immediately above.
                let plain = unsafe { NSString::retain_ptr(ptr::from_ref(string)) };
                let Some(plain) = plain else {
                    return;
                };
                (NSMutableAttributedString::from_nsstring(&plain), plain)
            } else {
                return;
            };

        let existing_origin = self.ime_has_marked_text().then(|| self.ivars().marked_origin.get()).flatten();
        let marked_len = marked_text.length();
        *self.ivars().marked_text.borrow_mut() = marked_text;

        let has_marked = marked_len > 0;
        if has_marked {
            let origin = compute_marked_origin(existing_origin, replacement_range, self.ivars().ime_document.borrow().as_ref());
            let sel_loc = selected_range.location.min(marked_len);
            self.ivars().marked_origin.set(Some(origin));
            self.ivars().marked_selection.set(NSRange::new(sel_loc, selected_range.length.min(marked_len - sel_loc)));
        } else {
            self.ivars().marked_origin.set(None);
            self.ivars().marked_selection.set(NSRange::new(0, 0));
        }
        if self.with_ime(|ime| ime.set_marked_text(has_marked)) {
            let source = self.current_input_source();
            *self.ivars().input_source.borrow_mut() = source;
            self.queue_event(WindowEvent::Ime(Ime::Enabled));
        }

        let utf8 = ns_string.to_string_utf8();
        let cursor_range = if ns_string.is_empty() {
            None
        } else {
            let len = ns_string.length();
            let location = selected_range.location.min(len);
            let end = selected_range.location.saturating_add(selected_range.length).min(len);
            Some((byte_of(&utf8, location), byte_of(&utf8, end)))
        };

        self.queue_event(WindowEvent::Ime(Ime::Preedit(utf8, cursor_range)));
    }

    pub(crate) fn ime_unmark_text(&self) {
        self.clear_marked_text_state();
        *self.ivars().ime_clauses.borrow_mut() = None;
        self.ivars().ime_replacement.set(None);
        *self.ivars().ime_document.borrow_mut() = None;
        if let Some(ctx) = self.existing_input_context() {
            ctx.discard_marked_text();
        }
        self.queue_event(WindowEvent::Ime(Ime::Preedit(String::new(), None)));
        let _ = self.with_ime(MacosIme::unmark_text);
    }

    pub(crate) fn ime_valid_attributes(&self) -> Retained<NSArray> {
        let underline = NSString::from_str("NSUnderline");
        let segment = NSString::from_str("NSMarkedClauseSegment");
        let ptrs = [underline.as_objc_ptr(), segment.as_objc_ptr()];
        // SAFETY: Both `NSString` values stay alive across `NSArray::from_ptrs`.
        unsafe { NSArray::from_ptrs(&ptrs) }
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
        let win_rect = self.convert_rect_to_view(rect, None);
        if let Some(host) = NSView::window(self) {
            host.convert_rect_to_screen(win_rect)
        } else {
            self.window().convert_rect_to_screen(win_rect)
        }
    }

    pub(crate) fn ime_insert_text(&self, string: &AnyObject, replacement_range: NSRange) {
        let text_str =
            if let Some(attr) = down_ref::<NSAttributedString>(string, class!(NSAttributedString)) {
                attr.string().to_string_utf8()
            } else if is_kind_of(string, class!(NSString)) {
                // SAFETY: Verified `isKindOfClass: NSString` immediately above.
                unsafe { NSString::read_ptr(ptr::from_ref(string)) }
            } else {
                return;
            };

        let has_marked = self.ime_has_marked_text();
        let action = self.with_ime(|ime| ime.insert_text(has_marked, &text_str));

        if matches!(action, InsertTextAction::CommitMarked | InsertTextAction::CommitDirect) {
            self.record_ime_replacement(replacement_range);
        }

        match action {
            InsertTextAction::CommitMarked => {
                self.clear_marked_text_state();
                self.queue_event(WindowEvent::Ime(Ime::Preedit(String::new(), None)));
                self.queue_event(WindowEvent::Ime(Ime::Commit(text_str)));
            }
            InsertTextAction::CommitDirect => {
                self.queue_event(WindowEvent::Ime(Ime::Commit(text_str)));
            }
            InsertTextAction::None => {
                if !has_marked {
                    let has_replacement = replacement_range.location != NSNotFound as NSUInteger;
                    let should_record = self.ivars().active_key_down.borrow().last().is_some_and(
                        |active| should_direct_commit(active, false, &text_str, has_replacement),
                    );
                    if should_record {
                        let resolved = self.resolve_ime_replacement(replacement_range);
                        if let Some(active) = self.ivars().active_key_down.borrow_mut().last_mut() {
                            match &mut active.commit {
                                Some(existing) => existing.push_str(&text_str),
                                None => active.commit = Some(text_str),
                            }
                            if resolved.is_some() {
                                active.replacement = resolved;
                            }
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn ime_do_command_by_selector(&self, command: Sel) {
        let has_marked = self.ime_has_marked_text();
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
                let has_marked = self.ime_has_marked_text();
                if self.with_ime(|ime| ime.on_input_source_changed(has_marked)) {
                    *self.ivars().input_source.borrow_mut() = current;
                    self.queue_event(WindowEvent::Ime(Ime::Disabled));
                }
            }
        }

        struct KeyDownGuard<'a> {
            view: &'a RuneView,
            pushed_direct: bool,
            frame: Option<KeyDownFrame>,
            prev_commands: Option<Vec<String>>,
        }
        impl Drop for KeyDownGuard<'_> {
            fn drop(&mut self) {
                if self.pushed_direct {
                    self.view.ivars().active_key_down.borrow_mut().pop();
                }
                if let Some(frame) = self.frame.take() {
                    self.view.with_ime(|ime| ime.restore_key_down(frame));
                }
                if let Some(prev) = self.prev_commands.take() {
                    *self.view.ivars().key_commands.borrow_mut() = prev;
                }
            }
        }
        let key_down_frame = self.with_ime(MacosIme::begin_key_down);
        let prev_commands = std::mem::take(&mut *self.ivars().key_commands.borrow_mut());
        let mut guard = KeyDownGuard {
            view: self,
            pushed_direct: false,
            frame: Some(key_down_frame),
            prev_commands: Some(prev_commands),
        };

        let is_repeat = event.event_type() == NSEventType::KeyDown && event.is_a_repeat();
        let route_to_ime = self.ivars().ime.get().should_handle_key_down_with_ime(
            self.ivars().ime_allowed.get(),
            self.ivars().ime_purpose.get(),
            is_repeat,
            self.ime_has_marked_text(),
        );
        if route_to_ime && event.event_type() == NSEventType::KeyDown {
            let ns_to_smol = |s: NSString| SmolStr::new(s.to_string_utf8());
            let flags = event.modifier_flags();
            let alt = flags.contains(NSEventModifierFlags::Option);
            self.ivars().active_key_down.borrow_mut().push(ActiveDirectKeyDown {
                chars: event.characters().map(ns_to_smol),
                chars_ignoring_mods: event.characters_ignoring_modifiers().map(ns_to_smol),
                ctrl: flags.contains(NSEventModifierFlags::Control),
                cmd: flags.contains(NSEventModifierFlags::Command),
                alt,
                option_as_alt: option_as_alt_matches(self.option_as_alt(), alt, flags.bits()),
                commit: None,
                replacement: None,
            });
            guard.pushed_direct = true;
        }

        let event = replace_event(event, self.option_as_alt());
        let mut handled_by_ime = false;
        if route_to_ime {
            if let Some(ctx) = self.input_context() {
                handled_by_ime = ctx.handle_event(&event);
            } else {
                let ptrs = [event.as_objc_ptr().cast_const()];
                // SAFETY: `event` stays alive across `NSArray::from_ptrs` and `interpretKeyEvents:`.
                unsafe {
                    let events_for_nsview = NSArray::from_ptrs(&ptrs);
                    let (): () = msg_send![self, interpretKeyEvents: events_for_nsview.as_ptr()];
                }
            }
            if self.ivars().ime.get().state() == ImeState::Committed {
                self.clear_marked_text_state();
            }
        }

        let (direct_commit, direct_commit_replacement) = if guard.pushed_direct {
            self.ivars().active_key_down.borrow_mut().last_mut().map_or((None, None), |active| {
                let commit = active.commit.take();
                let rep = active.replacement.take();
                let paired = commit.as_ref().map(|_| rep);
                (commit, paired)
            })
        } else {
            (None, None)
        };

        self.update_modifiers(&event, false);

        let saved_commands = guard.prev_commands.take().unwrap_or_default();
        let key_commands = std::mem::replace(&mut *self.ivars().key_commands.borrow_mut(), saved_commands);
        if guard.pushed_direct {
            guard.pushed_direct = false;
            self.ivars().active_key_down.borrow_mut().pop();
        }
        let frame = guard.frame.take().unwrap_or(key_down_frame);
        if self.with_ime(|ime| ime.finish_key_down(frame, handled_by_ime)) {
            let key_event = create_key_event(&event, true, is_repeat);
            self.dispatch_keyboard_event(
                WindowEvent::KeyboardInput {
                    device_id: DEVICE_ID,
                    event: key_event,
                    is_synthetic: false,
                },
                KeyEventMetadata { key_commands, direct_commit, direct_commit_replacement },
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

    pub(crate) fn ime_set_purpose(&self, purpose: ImePurpose) {
        self.ivars().ime_purpose.set(purpose);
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
                // SAFETY: `ctx` is a live `NSTextInputContext` on the main thread.
                unsafe {
                    let (): () = msg_send![&*ctx, activate];
                }
            }
            return;
        }

        self.clear_marked_text_state();
        *self.ivars().ime_clauses.borrow_mut() = None;
        self.ivars().ime_replacement.set(None);
        *self.ivars().ime_document.borrow_mut() = None;
        if self.with_ime(MacosIme::disable) {
            self.queue_event(WindowEvent::Ime(Ime::Disabled));
        }

        if action == InputContextAction::DeactivateIfCurrent
            && let Some(ctx) = self.existing_input_context()
        {
            // SAFETY: `RuneView` methods run on the main thread.
            let current = unsafe { NSTextInputContext::current_input_context() };
            if current.is_some_and(|cur| cur.is_equal(Some(ctx.as_any_object()))) {
                // SAFETY: `ctx` is a live `NSTextInputContext` on the main thread.
                unsafe {
                    let (): () = msg_send![&*ctx, deactivate];
                }
            }
        }
    }

    pub(crate) fn ime_set_cursor_area(&self, position: NSPoint, size: NSSize) {
        self.ivars().ime_position.set(position);
        self.ivars().ime_size.set(size);
        if let Some(ctx) = self.existing_input_context() {
            ctx.invalidate_character_coordinates();
        }
    }

    pub(crate) fn ime_finish_marked_text_on_mouse_down(&self, event: &NSEvent) {
        let has_marked = self.ivars().marked_text.borrow().length() > 0;
        if !self.with_ime(|ime| ime.begin_mouse_down(has_marked)) {
            return;
        }
        let mut fallback = self.ivars().marked_text.borrow().string().to_string_utf8();
        if let Some(ctx) = self.existing_input_context() {
            let _handled = ctx.handle_event(event);
            if self.ivars().marked_text.borrow().length() > 0 {
                fallback = self.ivars().marked_text.borrow().string().to_string_utf8();
                ctx.discard_marked_text();
            }
        }
        let still_marked = self.ivars().marked_text.borrow().length() > 0;
        if still_marked {
            fallback = self.ivars().marked_text.borrow().string().to_string_utf8();
        }
        match self.with_ime(|ime| ime.finish_mouse_down(still_marked, &fallback)) {
            MouseDownAction::None => {}
            MouseDownAction::ClearOnly => {
                self.clear_marked_text_state();
                self.queue_event(WindowEvent::Ime(Ime::Preedit(String::new(), None)));
            }
            MouseDownAction::CommitUnmarked => {
                self.queue_event(WindowEvent::Ime(Ime::Commit(fallback)));
            }
            MouseDownAction::ClearAndCommit => {
                self.clear_marked_text_state();
                self.queue_event(WindowEvent::Ime(Ime::Preedit(String::new(), None)));
                self.queue_event(WindowEvent::Ime(Ime::Commit(fallback)));
            }
        }
    }
}
