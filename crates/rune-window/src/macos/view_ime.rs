//! macOS `NSTextInputClient` protocol implementation on `RuneView`.

#![allow(unsafe_code)]

use std::ops::Range;
use std::ptr;

use rune_objc::app_kit::{
    NSEvent, NSEventModifierFlags, NSEventType, NSTextInputContext, NSView,
};
use rune_objc::foundation::{
    NSArray, NSAttributedString, NSDictionary, NSMutableAttributedString, NSNotFound, NSNumber,
    NSUserDefaults,
};
use rune_objc::{
    AnyObject, BOOL, NO, NSPoint, NSRange, NSRect, NSSize, NSString, NSUInteger, Retained, Sel,
    autoreleasepool, class, from_objc_bool, msg_send, msg_send_super, sel,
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
use crate::platform::macos::MacosImeDocument;
use crate::window::ImePurpose;

pub(crate) use super::ime::*;

/// User-default key AppKit's `NSKeyBindingManager` reads for its quoted-keystroke prefix
/// (defaulting to `"^q"` when unset).
pub(crate) const QUOTED_KEYSTROKE_BINDING_KEY: &str = "NSQuotedKeystrokeBinding";

/// Registers an empty [`QUOTED_KEYSTROKE_BINDING_KEY`] in `defaults`'s registration domain so
/// AppKit's built-in `^q` quoted-keystroke binding does not swallow `⌃Q` in `NSTextInputContext`,
/// while keeping any explicit user preference in the application or global domain intact.
pub(crate) fn disable_default_quoted_keystroke_binding_in(defaults: &NSUserDefaults) {
    autoreleasepool(|| {
        let key = NSString::from_str(QUOTED_KEYSTROKE_BINDING_KEY);
        let empty = NSString::from_str("");
        // SAFETY: Both `key` and `empty` are live non-null `NSString` pointers (`NSCopying`).
        let values = unsafe { NSDictionary::from_pairs(&[key.as_objc_ptr()], &[empty.as_objc_ptr()]) };
        // SAFETY: `values` maps an `NSString` key to an `NSString` value (property-list types);
        // `registerDefaults:` updates only the volatile in-memory registration domain.
        unsafe { defaults.register_defaults(&values) };
    });
}

/// Disables AppKit's built-in `^q` quoted-keystroke binding in `NSUserDefaults.standardUserDefaults`.
pub(crate) fn disable_default_quoted_keystroke_binding() {
    disable_default_quoted_keystroke_binding_in(&NSUserDefaults::standard_user_defaults());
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

    pub(crate) fn take_dead_key_preedit(&self) -> Option<(String, Option<(usize, usize)>)> {
        self.ivars().key_meta.borrow_mut().take_dead_key_preedit()
    }

    pub(crate) fn take_key_commands(&self) -> Vec<String> {
        self.ivars().key_meta.borrow_mut().take_key_commands()
    }

    pub(crate) fn discard_marked_text(&self) -> bool {
        *self.ivars().ime_clauses.borrow_mut() = None;
        self.ivars().ime_replacement.set(None);
        self.ivars().marked_origin.set(None);
        self.ivars().marked_selection.set(NSRange::new(0, 0));
        if !self.ime_has_marked_text() {
            return false;
        }
        // Clear marked text before notifying AppKit so a re-entrant `unmarkText` cannot commit it.
        self.clear_marked_text_state();
        self.with_ime(MacosIme::discard_marked_text);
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

    fn emit_direct_commit(&self, text: String, replacement: Option<Range<usize>>) {
        if replacement.is_some() { self.ivars().ime_replacement.set(replacement); }
        self.queue_event(WindowEvent::Ime(Ime::Commit(text)));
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

        let marked_len = marked_text.length();
        let has_marked = marked_len > 0;
        let pending = has_marked.then(|| {
            self.ivars().active_key_down.borrow_mut().last_mut().and_then(ActiveDirectKeyDown::take_commit_for_preedit)
        }).flatten();
        if let Some((commit, rep)) = pending { self.emit_direct_commit(commit, rep); }
        self.record_ime_replacement(replacement_range);
        let existing_origin = self.ime_has_marked_text().then(|| self.ivars().marked_origin.get()).flatten();
        *self.ivars().marked_text.borrow_mut() = marked_text;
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

        let has_replacement = replacement_range.location != NSNotFound as NSUInteger;
        let deferred = if !utf8.is_empty() && !has_replacement {
            let mut stack = self.ivars().active_key_down.borrow_mut();
            if let Some(active) = stack.last_mut().filter(|a| a.defer_dead_key_preedit) {
                active.deferred_preedit = Some((utf8.clone(), cursor_range));
                true
            } else {
                false
            }
        } else {
            if let Some(active) = self.ivars().active_key_down.borrow_mut().last_mut() {
                active.deferred_preedit = None;
            }
            false
        };
        if !deferred {
            self.queue_event(WindowEvent::Ime(Ime::Preedit(utf8, cursor_range)));
        }
    }

    pub(crate) fn ime_unmark_text(&self) {
        let marked = {
            let text = self.ivars().marked_text.borrow();
            if text.length() > 0 { text.string().to_string_utf8() } else { String::new() }
        };
        self.clear_marked_text_state();
        *self.ivars().ime_clauses.borrow_mut() = None;
        let action = self.with_ime(|ime| ime.unmark_text(&marked));
        if action != UnmarkTextAction::Commit {
            self.ivars().ime_replacement.set(None);
        }
        if let Some(ctx) = self.existing_input_context() {
            ctx.discard_marked_text();
        }
        self.queue_event(WindowEvent::Ime(Ime::Preedit(String::new(), None)));
        if action == UnmarkTextAction::Commit {
            self.queue_event(WindowEvent::Ime(Ime::Commit(marked)));
        }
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
        } else if let Some(window) = self.window() {
            window.convert_rect_to_screen(win_rect)
        } else {
            NSRect::default()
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
        let was_composing = self.ime_has_marked_text()
            || matches!(key_down_frame.old_state(), ImeState::Preedit | ImeState::Committed);
        let prev_commands = std::mem::take(&mut *self.ivars().key_commands.borrow_mut());
        let mut guard = KeyDownGuard {
            view: self,
            pushed_direct: false,
            frame: Some(key_down_frame),
            prev_commands: Some(prev_commands),
        };

        let ns_to_smol = |s: NSString| SmolStr::new(s.to_string_utf8());
        if event.event_type() == NSEventType::KeyDown {
            let flags = event.modifier_flags();
            let alt = flags.contains(NSEventModifierFlags::Option);
            let ctrl = flags.contains(NSEventModifierFlags::Control);
            let cmd = flags.contains(NSEventModifierFlags::Command);
            let option_as_alt = option_as_alt_matches(self.option_as_alt(), alt, flags.bits());
            let chars = event.characters().map(ns_to_smol);
            let defer_dead_key_preedit = should_defer_option_dead_key(
                was_composing,
                event.is_a_repeat().unwrap_or(false),
                alt,
                ctrl,
                cmd,
                option_as_alt,
                chars.as_deref(),
            );
            self.ivars().active_key_down.borrow_mut().push(ActiveDirectKeyDown {
                chars,
                chars_ignoring_mods: event.characters_ignoring_modifiers().map(ns_to_smol),
                ctrl,
                cmd,
                alt,
                option_as_alt,
                commit: None,
                replacement: None,
                defer_dead_key_preedit,
                deferred_preedit: None,
            });
            guard.pushed_direct = true;
        }

        let event = replace_event(event, self.option_as_alt());
        let mut handled_by_ime = false;
        if self.ivars().ime.get().should_route_key_down_to_ime(
            self.ivars().ime_allowed.get(),
            event.is_a_repeat().unwrap_or(false),
            self.ime_has_marked_text(),
        ) {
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

        let (direct_commit, direct_commit_replacement, deferred_preedit) = if guard.pushed_direct {
            self.ivars().active_key_down.borrow_mut().last_mut().map_or((None, None, None), |active| {
                let commit = active.commit.take();
                let rep = active.replacement.take();
                let paired = commit.as_ref().map(|_| rep);
                (commit, paired, active.deferred_preedit.take())
            })
        } else {
            (None, None, None)
        };

        self.update_modifiers(&event, false);

        let saved_commands = guard.prev_commands.take().unwrap_or_default();
        let key_commands = std::mem::replace(&mut *self.ivars().key_commands.borrow_mut(), saved_commands);
        if guard.pushed_direct {
            guard.pushed_direct = false;
            self.ivars().active_key_down.borrow_mut().pop();
        }
        let frame = guard.frame.take().unwrap_or(key_down_frame);
        let still_preedit = self.ivars().ime.get().state() == ImeState::Preedit && self.ime_has_marked_text();
        let forward = self.with_ime(|ime| ime.finish_key_down(frame, handled_by_ime));
        if let Some((preedit_text, preedit_cursor)) = deferred_preedit {
            if still_preedit
                && direct_commit.is_none()
                && key_commands.is_empty()
                && let Some(accent) = single_dead_key_accent(&preedit_text)
            {
                let mut key_event = create_key_event(&event, true, false);
                key_event.logical_key = crate::keyboard::Key::Dead(Some(accent));
                key_event.text = None;
                key_event.text_with_all_modifiers = None;
                self.dispatch_keyboard_event(
                    WindowEvent::KeyboardInput {
                        device_id: DEVICE_ID,
                        event: key_event,
                        is_synthetic: false,
                        time: super::gestures::event_time(&event),
                    },
                    KeyEventMetadata {
                        key_commands,
                        direct_commit,
                        direct_commit_replacement,
                        dead_key_preedit: Some((preedit_text, preedit_cursor)),
                    },
                );
                return;
            }
            if still_preedit {
                self.queue_event(WindowEvent::Ime(Ime::Preedit(preedit_text, preedit_cursor)));
            }
        }
        if forward {
            let key_event = create_key_event(&event, true, event.is_a_repeat().unwrap_or(false));
            self.dispatch_keyboard_event(
                WindowEvent::KeyboardInput {
                    device_id: DEVICE_ID,
                    event: key_event,
                    is_synthetic: false,
                    time: super::gestures::event_time(&event),
                },
                KeyEventMetadata {
                    key_commands,
                    direct_commit,
                    direct_commit_replacement,
                    dead_key_preedit: None,
                },
            );
        } else if let Some(text) = direct_commit {
            self.emit_direct_commit(text, direct_commit_replacement.flatten());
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
                time: super::gestures::event_time(&event),
            });
        }
    }

    pub(crate) fn ime_set_purpose(&self, purpose: ImePurpose) {
        self.with_ime(|ime| ime.set_purpose(purpose));
    }

    /// Activates `RuneView`'s `NSTextInputContext` when IME is allowed and the view is the active
    /// first responder of a key window, avoiding redundant `activate` calls if already current.
    pub(crate) fn ime_activate_input_context(&self, is_key_window: bool) {
        let action = self
            .ivars()
            .input_context
            .get()
            .on_responder_activated(self.ivars().ime_allowed.get(), is_key_window);
        if action == InputContextAction::Activate
            && let Some(ctx) = self.super_input_context()
        {
            // SAFETY: `RuneView` methods run on the main thread.
            let current = unsafe { NSTextInputContext::current_input_context() };
            if !current.is_some_and(|cur| cur.is_equal(Some(ctx.as_any_object()))) {
                // SAFETY: `ctx` is a live `NSTextInputContext` on the main thread.
                unsafe {
                    let (): () = msg_send![&*ctx, activate];
                }
            }
        }
    }

    pub(crate) fn ime_activate_if_active(&self) {
        self.ime_activate_input_context(self.is_active_first_responder());
    }

    pub(crate) fn ime_set_allowed(&self, ime_allowed: bool) {
        if self.ivars().ime_allowed.get() == ime_allowed {
            if ime_allowed {
                self.ime_activate_if_active();
            }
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

impl super::window::MacOsWindow {
    pub(crate) fn take_dead_key_preedit(&self) -> Option<(String, Option<(usize, usize)>)> {
        self.on_main(|d| d.view().take_dead_key_preedit())
    }
}

pub(super) unsafe extern "C-unwind" fn imp_become_first_responder(
    this: *mut AnyObject,
    _cmd: Sel,
) -> BOOL {
    if this.is_null() {
        return NO;
    }
    // SAFETY: Forwarding `becomeFirstResponder` to `NSView`'s superclass on the main thread.
    let ok: BOOL = unsafe { msg_send_super![this, class!(NSView), becomeFirstResponder] };
    if from_objc_bool(ok) {
        // SAFETY: Valid `RuneView` receiver on the main thread.
        let v = unsafe { this.cast::<RuneView>().as_ref() };
        if let Some(v) = v {
            let is_key = NSView::window(v).is_some_and(|w| w.is_key_window());
            v.ime_activate_input_context(is_key);
        }
    }
    ok
}

pub(super) unsafe extern "C-unwind" fn imp_insert_text(
    this: *mut AnyObject,
    _cmd: Sel,
    string: *const AnyObject,
    rep_range: NSRange,
) {
    // SAFETY: Valid `RuneView` and text object pointers from `NSTextInputClient`.
    let (v, s) = unsafe { (this.cast::<RuneView>().as_ref(), string.as_ref()) };
    if let (Some(v), Some(s)) = (v, s) {
        v.ime_insert_text(s, rep_range);
    }
}

pub(super) unsafe extern "C-unwind" fn imp_insert_text_plain(
    this: *mut AnyObject,
    _cmd: Sel,
    string: *const AnyObject,
) {
    // SAFETY: Valid `RuneView` and text object pointers from `-[NSResponder insertText:]`.
    let (v, s) = unsafe { (this.cast::<RuneView>().as_ref(), string.as_ref()) };
    if let (Some(v), Some(s)) = (v, s) {
        v.ime_insert_text(s, NSRange::new(NSNotFound as NSUInteger, 0));
    }
}
