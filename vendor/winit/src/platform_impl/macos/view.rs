#![allow(clippy::unnecessary_cast)]
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::ptr;

use objc2::rc::{Retained, WeakId};
use objc2::runtime::{AnyObject, Sel};
use objc2::{declare_class, msg_send_id, mutability, sel, ClassType, DeclaredClass};
use objc2_app_kit::{
    NSApplication, NSCursor, NSEvent, NSEventPhase, NSEventType, NSResponder, NSTextInputClient,
    NSTextInputContext, NSTrackingArea, NSTrackingAreaOptions, NSTrackingRectTag, NSView,
    NSViewFrameDidChangeNotification,
    NSWindowStyleMask,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSAttributedString, NSAttributedStringKey, NSCopying,
    NSMutableAttributedString, NSNotFound, NSNotificationCenter, NSObject, NSObjectProtocol,
    NSPoint, NSRange, NSRect, NSSize, NSString, NSUInteger,
};

use super::app_state::ApplicationDelegate;
use super::cursor::{default_cursor, invisible_cursor};
use super::event::{
    code_to_key, code_to_location, create_key_event, event_mods, lalt_pressed, ralt_pressed,
    scancode_to_physicalkey, KeyEventExtra,
};
use super::window::WinitWindow;
use super::DEVICE_ID;
use crate::dpi::{LogicalPosition, LogicalSize, PhysicalPosition};
use crate::event::{
    DeviceEvent, ElementState, Ime, KeyEvent, Modifiers, MouseButton, MouseScrollDelta, TouchPhase,
    WindowEvent,
};
use crate::keyboard::{Key, KeyCode, KeyLocation, ModifiersState, NamedKey};
use crate::platform::macos::OptionAsAlt;
use crate::platform_impl::macos_ime::{ImeState, InsertTextAction, MacosIme, MouseDownAction};
use crate::platform_impl::macos_ime::{InputContextAction, LazyInputContext};

#[derive(Debug)]
struct CursorState {
    visible: bool,
    cursor: Retained<NSCursor>,
}

impl Default for CursorState {
    fn default() -> Self {
        Self { visible: true, cursor: default_cursor() }
    }
}

bitflags::bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq)]
    struct ModLocationMask: u8 {
        const LEFT     = 0b0001;
        const RIGHT    = 0b0010;
    }
}
impl ModLocationMask {
    fn from_location(loc: KeyLocation) -> ModLocationMask {
        match loc {
            KeyLocation::Left => ModLocationMask::LEFT,
            KeyLocation::Right => ModLocationMask::RIGHT,
            _ => unreachable!(),
        }
    }
}

fn key_to_modifier(key: &Key) -> Option<ModifiersState> {
    match key {
        Key::Named(NamedKey::Alt) => Some(ModifiersState::ALT),
        Key::Named(NamedKey::Control) => Some(ModifiersState::CONTROL),
        Key::Named(NamedKey::Super) => Some(ModifiersState::SUPER),
        Key::Named(NamedKey::Shift) => Some(ModifiersState::SHIFT),
        _ => None,
    }
}

fn get_right_modifier_code(key: &Key) -> KeyCode {
    match key {
        Key::Named(NamedKey::Alt) => KeyCode::AltRight,
        Key::Named(NamedKey::Control) => KeyCode::ControlRight,
        Key::Named(NamedKey::Shift) => KeyCode::ShiftRight,
        Key::Named(NamedKey::Super) => KeyCode::SuperRight,
        _ => unreachable!(),
    }
}

fn get_left_modifier_code(key: &Key) -> KeyCode {
    match key {
        Key::Named(NamedKey::Alt) => KeyCode::AltLeft,
        Key::Named(NamedKey::Control) => KeyCode::ControlLeft,
        Key::Named(NamedKey::Shift) => KeyCode::ShiftLeft,
        Key::Named(NamedKey::Super) => KeyCode::SuperLeft,
        _ => unreachable!(),
    }
}

#[derive(Debug)]
pub struct ViewState {
    /// Strong reference to the global application state.
    app_delegate: Retained<ApplicationDelegate>,

    cursor_state: RefCell<CursorState>,
    /// Last converted physical cursor position (as `f64` bit patterns) emitted via `CursorMoved`.
    /// Cleared on cursor enter/exit and view geometry or backing scale changes so stationary
    /// scroll, momentum, and gesture ticks can skip redundant synthetic `CursorMoved` events.
    last_mouse_location: Cell<Option<(u64, u64)>>,
    ime_position: Cell<NSPoint>,
    ime_size: Cell<NSSize>,
    modifiers: Cell<Modifiers>,
    phys_modifiers: RefCell<HashMap<Key, ModLocationMask>>,
    tracking_rect: Cell<Option<NSTrackingRectTag>>,
    ime: Cell<MacosIme>,
    input_source: RefCell<String>,

    /// True iff the application wants IME events.
    ///
    /// Can be set using `set_ime_allowed`
    ime_allowed: Cell<bool>,
    input_context: Cell<LazyInputContext>,

    marked_text: RefCell<Retained<NSMutableAttributedString>>,
    /// Rune: non-`noop:` selector names AppKit sent to `doCommandBySelector:` during the
    /// active `keyDown:`'s `interpretKeyEvents:` pass.
    key_commands: RefCell<Vec<String>>,
    accepts_first_mouse: bool,

    // Weak reference because the window keeps a strong reference to the view
    _ns_window: WeakId<WinitWindow>,

    /// The state of the `Option` as `Alt`.
    option_as_alt: Cell<OptionAsAlt>,
}

declare_class!(
    pub(super) struct WinitView;

    unsafe impl ClassType for WinitView {
        #[inherits(NSResponder, NSObject)]
        type Super = NSView;
        type Mutability = mutability::MainThreadOnly;
        const NAME: &'static str = "WinitView";
    }

    impl DeclaredClass for WinitView {
        type Ivars = ViewState;
    }

    unsafe impl WinitView {
        #[method(isFlipped)]
        fn is_flipped(&self) -> bool {
            // `winit` uses the upper-left corner as the origin.
            true
        }

        #[method(viewDidMoveToWindow)]
        fn view_did_move_to_window(&self) {
            trace_scope!("viewDidMoveToWindow");
            self.ivars().last_mouse_location.set(None);
            if let Some(tracking_rect) = self.ivars().tracking_rect.take() {
                self.removeTrackingRect(tracking_rect);
            }

            let rect = self.frame();
            let tracking_rect = unsafe {
                self.addTrackingRect_owner_userData_assumeInside(rect, self, ptr::null_mut(), false)
            };
            assert_ne!(tracking_rect, 0, "failed adding tracking rect");
            self.ivars().tracking_rect.set(Some(tracking_rect));
        }

        #[method(frameDidChange:)]
        fn frame_did_change(&self, _event: &NSEvent) {
            trace_scope!("frameDidChange:");
            self.ivars().last_mouse_location.set(None);
            if let Some(tracking_rect) = self.ivars().tracking_rect.take() {
                self.removeTrackingRect(tracking_rect);
            }

            let rect = self.frame();
            let tracking_rect = unsafe {
                self.addTrackingRect_owner_userData_assumeInside(rect, self, ptr::null_mut(), false)
            };
            assert_ne!(tracking_rect, 0, "failed adding tracking rect");
            self.ivars().tracking_rect.set(Some(tracking_rect));

            // Emit resize event here rather than from windowDidResize because:
            // 1. When a new window is created as a tab, the frame size may change without a window resize occurring.
            // 2. Even when a window resize does occur on a new tabbed window, it contains the wrong size (includes tab height).
            let logical_size = LogicalSize::new(rect.size.width as f64, rect.size.height as f64);
            let size = logical_size.to_physical::<u32>(self.scale_factor());
            self.queue_event(WindowEvent::Resized(size));
        }

        #[method(viewDidChangeBackingProperties)]
        fn view_did_change_backing_properties(&self) {
            trace_scope!("viewDidChangeBackingProperties");
            self.ivars().last_mouse_location.set(None);
            // SAFETY: `WinitView` inherits from `NSView`; forward to `super` so AppKit
            // keeps the view's backing properties (such as layer `contentsScale`) updated.
            let _: () = unsafe { objc2::msg_send![super(self), viewDidChangeBackingProperties] };
        }

        #[method(drawRect:)]
        fn draw_rect(&self, _rect: NSRect) {
            trace_scope!("drawRect:");

            // It's a workaround for https://github.com/rust-windowing/winit/issues/2640, don't replace with `self.window_id()`.
            if let Some(window) = self.ivars()._ns_window.load() {
                self.ivars().app_delegate.handle_redraw(window.id());
            }

            // This is a direct subclass of NSView, no need to call superclass' drawRect:
        }

        #[method(acceptsFirstResponder)]
        fn accepts_first_responder(&self) -> bool {
            trace_scope!("acceptsFirstResponder");
            true
        }

        // Rune: return `nil` until IME is allowed (or marked text is active) so AppKit does not
        // eagerly instantiate `NSTextInputContext` / Writing Tools during window creation before
        // any text field has focus.
        #[method_id(inputContext)]
        fn input_context(&self) -> Option<Retained<NSTextInputContext>> {
            trace_scope!("inputContext");
            let has_marked_text = self.ivars().marked_text.borrow().length() > 0;
            if self
                .ivars()
                .input_context
                .get()
                .should_expose(self.ivars().ime_allowed.get(), has_marked_text)
            {
                self.super_input_context()
            } else {
                None
            }
        }

        // This is necessary to prevent a beefy terminal error on MacBook Pros:
        // IMKInputSession [0x7fc573576ff0 presentFunctionRowItemTextInputViewWithEndpoint:completionHandler:] : [self textInputContext]=0x7fc573558e10 *NO* NSRemoteViewController to client, NSError=Error Domain=NSCocoaErrorDomain Code=4099 "The connection from pid 0 was invalidated from this process." UserInfo={NSDebugDescription=The connection from pid 0 was invalidated from this process.}, com.apple.inputmethod.EmojiFunctionRowItem
        // TODO: Add an API extension for using `NSTouchBar`
        #[method_id(touchBar)]
        fn touch_bar(&self) -> Option<Retained<NSObject>> {
            trace_scope!("touchBar");
            None
        }

        #[method(resetCursorRects)]
        fn reset_cursor_rects(&self) {
            trace_scope!("resetCursorRects");
            let bounds = self.bounds();
            let cursor_state = self.ivars().cursor_state.borrow();
            let is_default_arrow = cursor_state.visible && cursor_state.cursor == default_cursor();
            let (inset_edges, inset_top) = if cursor_state.visible && !is_default_arrow {
                NSView::window(self).map_or((false, false), |window| {
                    cursor_rect_inset_flags(window.styleMask())
                })
            } else {
                (false, false)
            };
            // Rune: omit `addCursorRect` for the default visible `arrowCursor` and inset custom
            // visible cursor rects inside titled resizable windows so `WinitView` does not
            // override `NSThemeFrame`'s inner edge-resize hit zone when the window is key.
            // We correctly invoke `addCursorRect` only from inside `resetCursorRects`.
            match cursor_rect_action(
                cursor_state.visible,
                is_default_arrow,
                bounds,
                inset_edges,
                inset_top,
            ) {
                None => {},
                Some((CursorRectKind::Invisible, rect)) => {
                    self.addCursorRect_cursor(rect, &invisible_cursor());
                },
                Some((CursorRectKind::Custom, rect)) => {
                    self.addCursorRect_cursor(rect, &cursor_state.cursor);
                },
            }
        }
    }

    unsafe impl NSTextInputClient for WinitView {
        #[method(hasMarkedText)]
        fn has_marked_text(&self) -> bool {
            trace_scope!("hasMarkedText");
            self.ivars().marked_text.borrow().length() > 0
        }

        #[method(markedRange)]
        fn marked_range(&self) -> NSRange {
            trace_scope!("markedRange");
            let length = self.ivars().marked_text.borrow().length();
            if length > 0 {
                NSRange::new(0, length)
            } else {
                // Documented to return `{NSNotFound, 0}` if there is no marked range.
                NSRange::new(NSNotFound as NSUInteger, 0)
            }
        }

        #[method(selectedRange)]
        fn selected_range(&self) -> NSRange {
            trace_scope!("selectedRange");
            // Rune: the app's selection in the text it published, so the input method can
            // reconvert it.
            if self.ivars().marked_text.borrow().length() == 0 {
                if let Some(range) = super::ime_text::TEXT.with_borrow(|t| t.as_ref().map(|(text, sel)| {
                    let a = super::ime_text::utf16_of(text, sel.start);
                    NSRange::new(a, super::ime_text::utf16_of(text, sel.end) - a)
                })) {
                    return range;
                }
            }
            // Documented to return `{NSNotFound, 0}` if there is no selection.
            NSRange::new(NSNotFound as NSUInteger, 0)
        }

        #[method(setMarkedText:selectedRange:replacementRange:)]
        fn set_marked_text(
            &self,
            string: &NSObject,
            selected_range: NSRange,
            replacement_range: NSRange,
        ) {
            trace_scope!("setMarkedText:selectedRange:replacementRange:");

            // Rune: a reconversion names the range of the published text the marked text replaces.
            if replacement_range.location != NSNotFound as NSUInteger {
                super::ime_text::TEXT.with_borrow(|t| if let Some((text, _)) = t {
                    let a = super::ime_text::byte_of(text, replacement_range.location);
                    let b = super::ime_text::byte_of(text, replacement_range.location + replacement_range.length);
                    super::ime_text::REPLACEMENT.with_borrow_mut(|r| *r = Some(a..b));
                });
            }

            // SAFETY: This method is guaranteed to get either a `NSString` or a `NSAttributedString`.
            let (marked_text, string) = if string.is_kind_of::<NSAttributedString>() {
                let string: *const NSObject = string;
                let string: *const NSAttributedString = string.cast();
                let string = unsafe { &*string };
                // Rune: the clauses, by the input method's clause segments and underlines.
                let clauses = marked_clauses(string);
                super::ime_text::CLAUSES.with_borrow_mut(|c| *c = Some((string.string().to_string(), clauses)));
                (
                    NSMutableAttributedString::from_attributed_nsstring(string),
                    string.string(),
                )
            } else {
                let string: *const NSObject = string;
                let string: *const NSString = string.cast();
                let string = unsafe { &*string };
                (
                    NSMutableAttributedString::from_nsstring(string),
                    string.copy(),
                )
            };

            // Update marked text.
            *self.ivars().marked_text.borrow_mut() = marked_text;

            let has_marked_text = unsafe { self.hasMarkedText() };
            // Notify IME is active if application still doesn't know it.
            if self.with_ime(|ime| ime.set_marked_text(has_marked_text)) {
                *self.ivars().input_source.borrow_mut() = self.current_input_source();
                self.queue_event(WindowEvent::Ime(Ime::Enabled));
            }

            let cursor_range = if string.is_empty() {
                // An empty string basically means that there's no preedit, so indicate that by
                // sending a `None` cursor range.
                None
            } else {
                // Clamp to string length to avoid NSRangeException from out-of-bounds
                // indices sent by macOS IME (e.g. native Pinyin, see
                // https://github.com/alacritty/alacritty/issues/8791).
                let len = string.length();
                let location = selected_range.location.min(len);
                let end = selected_range.end().min(len);
                // Convert the selected range from UTF-16 indices to UTF-8 indices.
                let sub_string_a = unsafe { string.substringToIndex(location) };
                let sub_string_b = unsafe { string.substringToIndex(end) };
                let lowerbound_utf8 = sub_string_a.len();
                let upperbound_utf8 = sub_string_b.len();
                Some((lowerbound_utf8, upperbound_utf8))
            };

            // Send WindowEvent for updating marked text
            self.queue_event(WindowEvent::Ime(Ime::Preedit(string.to_string(), cursor_range)));
        }

        #[method(unmarkText)]
        fn unmark_text(&self) {
            trace_scope!("unmarkText");
            *self.ivars().marked_text.borrow_mut() = NSMutableAttributedString::new();

            if let Some(input_context) = self.existing_input_context() {
                input_context.discardMarkedText();
            }

            self.queue_event(WindowEvent::Ime(Ime::Preedit(String::new(), None)));
            if !self.with_ime(MacosIme::unmark_text) {
                tracing::warn!("Expected to have IME enabled when receiving unmarkText");
            }
        }

        #[method_id(validAttributesForMarkedText)]
        fn valid_attributes_for_marked_text(&self) -> Retained<NSArray<NSAttributedStringKey>> {
            trace_scope!("validAttributesForMarkedText");
            // Rune: the underline and clause segments, which carry a composition's clauses.
            NSArray::from_vec(vec![NSString::from_str("NSUnderline"), NSString::from_str("NSMarkedClauseSegment")])
        }

        #[method_id(attributedSubstringForProposedRange:actualRange:)]
        fn attributed_substring_for_proposed_range(
            &self,
            range: NSRange,
            actual_range: *mut NSRange,
        ) -> Option<Retained<NSAttributedString>> {
            trace_scope!("attributedSubstringForProposedRange:actualRange:");
            // Rune: the published text, for reconversion and Look Up.
            super::ime_text::TEXT.with_borrow(|t| {
                let (text, _) = t.as_ref()?;
                let a = super::ime_text::byte_of(text, range.location);
                let b = super::ime_text::byte_of(text, range.location.saturating_add(range.length));
                if a >= b { return None; }
                if !actual_range.is_null() {
                    let ua = super::ime_text::utf16_of(text, a);
                    // SAFETY: AppKit's out-parameter, checked non-null.
                    unsafe { *actual_range = NSRange::new(ua, super::ime_text::utf16_of(text, b) - ua) };
                }
                Some(NSAttributedString::from_nsstring(&NSString::from_str(&text[a..b])))
            })
        }

        #[method(characterIndexForPoint:)]
        fn character_index_for_point(&self, _point: NSPoint) -> NSUInteger {
            trace_scope!("characterIndexForPoint:");
            0
        }

        #[method(firstRectForCharacterRange:actualRange:)]
        fn first_rect_for_character_range(
            &self,
            _range: NSRange,
            _actual_range: *mut NSRange,
        ) -> NSRect {
            trace_scope!("firstRectForCharacterRange:actualRange:");
            let rect = NSRect::new(
                self.ivars().ime_position.get(),
                self.ivars().ime_size.get()
            );
            // Return value is expected to be in screen coordinates, so we need a conversion here
            self.window()
                .convertRectToScreen(self.convertRect_toView(rect, None))
        }

        #[method(insertText:replacementRange:)]
        fn insert_text(&self, string: &NSObject, replacement_range: NSRange) {
            trace_scope!("insertText:replacementRange:");

            // SAFETY: This method is guaranteed to get either a `NSString` or a `NSAttributedString`.
            let string = if string.is_kind_of::<NSAttributedString>() {
                let string: *const NSObject = string;
                let string: *const NSAttributedString = string.cast();
                unsafe { &*string }.string().to_string()
            } else {
                let string: *const NSObject = string;
                let string: *const NSString = string.cast();
                unsafe { &*string }.to_string()
            };

            // Rune: clear marked text immediately on commit as required by `NSTextInputClient`,
            // commit direct inserts outside `keyDown:` (Emoji & Symbols picker, dictation),
            // honor `replacement_range` when committing, and let `MacosIme` forward a follow-up
            // `insertText:` (e.g. Space ending a Telex word or punctuation after a Korean syllable)
            // in the same `keyDown:`.
            let has_marked_text = unsafe { self.hasMarkedText() };
            let action = self.with_ime(|ime| ime.insert_text(has_marked_text, &string));
            if matches!(action, InsertTextAction::CommitMarked | InsertTextAction::CommitDirect)
                && replacement_range.location != NSNotFound as NSUInteger
            {
                super::ime_text::TEXT.with_borrow(|t| if let Some((text, _)) = t {
                    let a = super::ime_text::byte_of(text, replacement_range.location);
                    let b = super::ime_text::byte_of(
                        text,
                        replacement_range.location.saturating_add(replacement_range.length),
                    );
                    super::ime_text::REPLACEMENT.with_borrow_mut(|r| *r = Some(a..b));
                });
            }
            match action {
                InsertTextAction::CommitMarked => {
                    *self.ivars().marked_text.borrow_mut() = NSMutableAttributedString::new();
                    self.queue_event(WindowEvent::Ime(Ime::Preedit(String::new(), None)));
                    self.queue_event(WindowEvent::Ime(Ime::Commit(string)));
                },
                InsertTextAction::CommitDirect => {
                    self.queue_event(WindowEvent::Ime(Ime::Commit(string)));
                },
                InsertTextAction::None => {},
            }
        }

        // Basically, we're sent this message whenever a keyboard event that doesn't generate a "human
        // readable" character happens, i.e. newlines, tabs, and Ctrl+C.
        #[method(doCommandBySelector:)]
        fn do_command_by_selector(&self, command: Sel) {
            trace_scope!("doCommandBySelector:");
            let has_marked_text = unsafe { self.hasMarkedText() };
            if self.with_ime(|ime| ime.do_command_by_selector(has_marked_text, command == sel!(noop:))) {
                self.ivars().key_commands.borrow_mut().push(command.name().to_owned());
            }
        }
    }

    unsafe impl WinitView {
        #[method(keyDown:)]
        fn key_down(&self, event: &NSEvent) {
            trace_scope!("keyDown:");
            if self.is_ime_enabled() {
                let mut prev_input_source = self.ivars().input_source.borrow_mut();
                let current_input_source = self.current_input_source();
                if *prev_input_source != current_input_source {
                    // Rune: keep active marked text enabled through `interpretKeyEvents:` so a
                    // conversion commit is not dropped when the input source changes mid-preedit.
                    let has_marked_text = unsafe { self.hasMarkedText() };
                    if self.with_ime(|ime| ime.on_input_source_changed(has_marked_text)) {
                        *prev_input_source = current_input_source;
                        drop(prev_input_source);
                        self.queue_event(WindowEvent::Ime(Ime::Disabled));
                    }
                }
            }

            // Get the characters from the event.
            let old_ime_state = self.with_ime(MacosIme::begin_key_down);
            self.ivars().key_commands.borrow_mut().clear();
            super::ime_text::KEY_COMMANDS.with_borrow_mut(|slot| *slot = None);
            let event = replace_event(event, self.option_as_alt());

            // The `interpretKeyEvents` function might call
            // `setMarkedText`, `insertText`, and `doCommandBySelector`.
            // It's important that we call this before queuing the KeyboardInput, because
            // we must send the `KeyboardInput` event during IME if it triggered
            // `doCommandBySelector`. (doCommandBySelector means that the keyboard input
            // is not handled by IME and should be handled by the application)
            if self.ivars().ime_allowed.get() {
                let events_for_nsview = NSArray::from_slice(&[&*event]);
                unsafe { self.interpretKeyEvents(&events_for_nsview) };

                // If the text was committed we must treat the next keyboard event as IME related.
                if self.ivars().ime.get().state() == ImeState::Committed {
                    // Remove any marked text, so normal input can continue.
                    *self.ivars().marked_text.borrow_mut() = NSMutableAttributedString::new();
                }
            }

            self.update_modifiers(&event, false);

            let key_commands = std::mem::take(&mut *self.ivars().key_commands.borrow_mut());
            if self.with_ime(|ime| ime.finish_key_down(old_ime_state)) {
                if !key_commands.is_empty() {
                    let id = self.window().id();
                    super::ime_text::KEY_COMMANDS
                        .with_borrow_mut(|slot| *slot = Some((id, key_commands)));
                }
                let key_event = create_key_event(&event, true, unsafe { event.isARepeat() });
                self.queue_event(WindowEvent::KeyboardInput {
                    device_id: DEVICE_ID,
                    event: key_event,
                    is_synthetic: false,
                });
            }
        }

        #[method(keyUp:)]
        fn key_up(&self, event: &NSEvent) {
            trace_scope!("keyUp:");

            let event = replace_event(event, self.option_as_alt());
            self.update_modifiers(&event, false);

            // We want to send keyboard input when we are currently in the ground state.
            if self.ivars().ime.get().should_emit_key_up() {
                self.queue_event(WindowEvent::KeyboardInput {
                    device_id: DEVICE_ID,
                    event: create_key_event(&event, false, false),
                    is_synthetic: false,
                });
            }
        }

        #[method(flagsChanged:)]
        fn flags_changed(&self, event: &NSEvent) {
            trace_scope!("flagsChanged:");

            super::ime_text::KEY_COMMANDS.with_borrow_mut(|slot| *slot = None);
            self.update_modifiers(event, true);
        }

        #[method(insertTab:)]
        fn insert_tab(&self, _sender: Option<&AnyObject>) {
            trace_scope!("insertTab:");
            let window = self.window();
            if let Some(first_responder) = window.firstResponder() {
                if *first_responder == ***self {
                    window.selectNextKeyView(Some(self))
                }
            }
        }

        #[method(insertBackTab:)]
        fn insert_back_tab(&self, _sender: Option<&AnyObject>) {
            trace_scope!("insertBackTab:");
            let window = self.window();
            if let Some(first_responder) = window.firstResponder() {
                if *first_responder == ***self {
                    window.selectPreviousKeyView(Some(self))
                }
            }
        }

        // Allows us to receive Cmd-. (the shortcut for closing a dialog)
        // https://bugs.eclipse.org/bugs/show_bug.cgi?id=300620#c6
        #[method(cancelOperation:)]
        fn cancel_operation(&self, _sender: Option<&AnyObject>) {
            let mtm = MainThreadMarker::from(self);
            trace_scope!("cancelOperation:");

            let event = NSApplication::sharedApplication(mtm)
                .currentEvent()
                .expect("could not find current event");

            self.update_modifiers(&event, false);
            let event = create_key_event(&event, true, unsafe { event.isARepeat() });

            self.queue_event(WindowEvent::KeyboardInput {
                device_id: DEVICE_ID,
                event,
                is_synthetic: false,
            });
        }

        // In the past (?), `mouseMoved:` events were not generated when the
        // user hovered over a window from a separate window, and as such the
        // application might not know the location of the mouse in the event.
        //
        // To fix this, we emit `mouse_motion` inside of mouse click, mouse
        // scroll, magnify and other gesture event handlers, to ensure that
        // the application's state of where the mouse click was located is up
        // to date.
        //
        // See https://github.com/rust-windowing/winit/pull/1490 for history.

        #[method(mouseDown:)]
        fn mouse_down(&self, event: &NSEvent) {
            trace_scope!("mouseDown:");
            self.finish_marked_text_on_mouse_down(event);
            self.mouse_motion(event);
            self.mouse_click(event, ElementState::Pressed);
        }

        #[method(mouseUp:)]
        fn mouse_up(&self, event: &NSEvent) {
            trace_scope!("mouseUp:");
            self.mouse_motion(event);
            self.mouse_click(event, ElementState::Released);
        }

        #[method(rightMouseDown:)]
        fn right_mouse_down(&self, event: &NSEvent) {
            trace_scope!("rightMouseDown:");
            self.finish_marked_text_on_mouse_down(event);
            self.mouse_motion(event);
            self.mouse_click(event, ElementState::Pressed);
        }

        #[method(rightMouseUp:)]
        fn right_mouse_up(&self, event: &NSEvent) {
            trace_scope!("rightMouseUp:");
            self.mouse_motion(event);
            self.mouse_click(event, ElementState::Released);
        }

        #[method(otherMouseDown:)]
        fn other_mouse_down(&self, event: &NSEvent) {
            trace_scope!("otherMouseDown:");
            self.finish_marked_text_on_mouse_down(event);
            self.mouse_motion(event);
            self.mouse_click(event, ElementState::Pressed);
        }

        #[method(otherMouseUp:)]
        fn other_mouse_up(&self, event: &NSEvent) {
            trace_scope!("otherMouseUp:");
            self.mouse_motion(event);
            self.mouse_click(event, ElementState::Released);
        }

        // No tracing on these because that would be overly verbose

        #[method(mouseMoved:)]
        fn mouse_moved(&self, event: &NSEvent) {
            self.mouse_motion(event);
        }

        #[method(mouseDragged:)]
        fn mouse_dragged(&self, event: &NSEvent) {
            self.mouse_motion(event);
        }

        #[method(rightMouseDragged:)]
        fn right_mouse_dragged(&self, event: &NSEvent) {
            self.mouse_motion(event);
        }

        #[method(otherMouseDragged:)]
        fn other_mouse_dragged(&self, event: &NSEvent) {
            self.mouse_motion(event);
        }

        #[method(mouseEntered:)]
        fn mouse_entered(&self, _event: &NSEvent) {
            trace_scope!("mouseEntered:");
            self.ivars().last_mouse_location.set(None);
            self.queue_event(WindowEvent::CursorEntered {
                device_id: DEVICE_ID,
            });
        }

        #[method(mouseExited:)]
        fn mouse_exited(&self, _event: &NSEvent) {
            trace_scope!("mouseExited:");
            self.ivars().last_mouse_location.set(None);

            self.queue_event(WindowEvent::CursorLeft {
                device_id: DEVICE_ID,
            });
        }

        #[method(scrollWheel:)]
        fn scroll_wheel(&self, event: &NSEvent) {
            trace_scope!("scrollWheel:");

            self.mouse_motion_if_changed(event);

            let delta = {
                let (x, y) = unsafe { (event.scrollingDeltaX(), event.scrollingDeltaY()) };
                if unsafe { event.hasPreciseScrollingDeltas() } {
                    let delta = LogicalPosition::new(x, y).to_physical(self.scale_factor());
                    MouseScrollDelta::PixelDelta(delta)
                } else {
                    MouseScrollDelta::LineDelta(x as f32, y as f32)
                }
            };

            // The "momentum phase," if any, has higher priority than touch phase (the two should
            // be mutually exclusive anyhow, which is why the API is rather incoherent). If no momentum
            // phase is recorded (or rather, the started/ended/cancelled cases of the momentum phase)
            // then we report the touch phase. Rune: preserve `NSEventPhase::Cancelled` as
            // `TouchPhase::Cancelled` instead of folding it into `TouchPhase::Ended`.
            let phase = scroll_wheel_phase(
                unsafe { event.momentumPhase() },
                unsafe { event.phase() },
            );

            self.update_modifiers(event, false);

            if self.ivars().app_delegate.allows_device_events() {
                self.ivars()
                    .app_delegate
                    .maybe_queue_device_event(DeviceEvent::MouseWheel { delta });
            }
            self.queue_event(WindowEvent::MouseWheel {
                device_id: DEVICE_ID,
                delta,
                phase,
            });
        }

        #[method(magnifyWithEvent:)]
        fn magnify_with_event(&self, event: &NSEvent) {
            trace_scope!("magnifyWithEvent:");

            self.mouse_motion_if_changed(event);
            self.update_modifiers(event, false);

            #[allow(non_upper_case_globals)]
            let phase = match unsafe { event.phase() } {
                NSEventPhase::Began => TouchPhase::Started,
                NSEventPhase::Changed => TouchPhase::Moved,
                NSEventPhase::Cancelled => TouchPhase::Cancelled,
                NSEventPhase::Ended => TouchPhase::Ended,
                _ => return,
            };

            self.queue_event(WindowEvent::PinchGesture {
                device_id: DEVICE_ID,
                delta: unsafe { event.magnification() },
                phase,
            });
        }

        #[method(smartMagnifyWithEvent:)]
        fn smart_magnify_with_event(&self, event: &NSEvent) {
            trace_scope!("smartMagnifyWithEvent:");

            self.mouse_motion_if_changed(event);
            self.update_modifiers(event, false);

            self.queue_event(WindowEvent::DoubleTapGesture {
                device_id: DEVICE_ID,
            });
        }

        #[method(rotateWithEvent:)]
        fn rotate_with_event(&self, event: &NSEvent) {
            trace_scope!("rotateWithEvent:");

            self.mouse_motion_if_changed(event);
            self.update_modifiers(event, false);

            #[allow(non_upper_case_globals)]
            let phase = match unsafe { event.phase() } {
                NSEventPhase::Began => TouchPhase::Started,
                NSEventPhase::Changed => TouchPhase::Moved,
                NSEventPhase::Cancelled => TouchPhase::Cancelled,
                NSEventPhase::Ended => TouchPhase::Ended,
                _ => return,
            };

            self.queue_event(WindowEvent::RotationGesture {
                device_id: DEVICE_ID,
                delta: unsafe { event.rotation() },
                phase,
            });
        }

        #[method(swipeWithEvent:)]
        fn swipe_with_event(&self, event: &NSEvent) {
            trace_scope!("swipeWithEvent:");

            // Rune: some mice (such as Logitech MX Master with Logi Options+) and three-finger
            // page-navigation trackpad swipes report back/forward as `NSEventTypeSwipe` rather
            // than `otherMouseDown:`/`otherMouseUp:` buttons 3 and 4.
            const _: () = {
                assert!(super::swipe::PHASE_NONE == NSEventPhase::None.0 as u64);
                assert!(super::swipe::PHASE_BEGAN == NSEventPhase::Began.0 as u64);
                assert!(super::swipe::PHASE_STATIONARY == NSEventPhase::Stationary.0 as u64);
                assert!(super::swipe::PHASE_CHANGED == NSEventPhase::Changed.0 as u64);
                assert!(super::swipe::PHASE_ENDED == NSEventPhase::Ended.0 as u64);
                assert!(super::swipe::PHASE_CANCELLED == NSEventPhase::Cancelled.0 as u64);
                assert!(super::swipe::PHASE_MAY_BEGIN == NSEventPhase::MayBegin.0 as u64);
            };
            let Some(button) = super::swipe::swipe_button(
                unsafe { event.deltaX() } as f64,
                unsafe { event.deltaY() } as f64,
                unsafe { event.phase() }.0 as u64,
            ) else {
                return;
            };

            self.mouse_motion_if_changed(event);
            self.update_modifiers(event, false);

            self.queue_event(WindowEvent::MouseInput {
                device_id: DEVICE_ID,
                state: ElementState::Pressed,
                button,
            });
            self.queue_event(WindowEvent::MouseInput {
                device_id: DEVICE_ID,
                state: ElementState::Released,
                button,
            });
        }

        #[method(pressureChangeWithEvent:)]
        fn pressure_change_with_event(&self, event: &NSEvent) {
            trace_scope!("pressureChangeWithEvent:");

            self.queue_event(WindowEvent::TouchpadPressure {
                device_id: DEVICE_ID,
                pressure: unsafe { event.pressure() },
                stage: unsafe { event.stage() } as i64,
            });
        }

        // Allows us to receive Ctrl-Tab and Ctrl-Esc.
        // Note that this *doesn't* help with any missing Cmd inputs.
        // https://github.com/chromium/chromium/blob/a86a8a6bcfa438fa3ac2eba6f02b3ad1f8e0756f/ui/views/cocoa/bridged_content_view.mm#L816
        #[method(_wantsKeyDownForEvent:)]
        fn wants_key_down_for_event(&self, _event: &NSEvent) -> bool {
            trace_scope!("_wantsKeyDownForEvent:");
            true
        }

        #[method(acceptsFirstMouse:)]
        fn accepts_first_mouse(&self, event: Option<&NSEvent>) -> bool {
            trace_scope!("acceptsFirstMouse:");
            let accepts = self.ivars().accepts_first_mouse;
            FIRST_MOUSE.set(if accepts { event.and_then(first_mouse_key) } else { None });
            accepts
        }

        #[method(quickLookWithEvent:)]
        fn quick_look_with_event(&self, event: &NSEvent) {
            trace_scope!("quickLookWithEvent:");

            // Rune: three-finger tap, force click, and AppKit-routed `Ctrl+Cmd+D` invoke
            // `quickLookWithEvent:` on `WinitView`. Record the top-down logical view point and
            // emit `CursorMoved` so the host presents `showDefinitionForAttributedString:atPoint:`
            // synchronously while this `NSEvent` is current.
            // SAFETY: `event` is a live `NSEvent` on the main thread; for key-triggered Look Up,
            // `locationInWindow` can be `(0, 0)`, so query the hosting `NSWindow`'s live pointer.
            let window_point: NSPoint = if unsafe { event.r#type() } == NSEventType::KeyDown {
                NSView::window(self)
                    .map(|w| unsafe { objc2::msg_send![&*w, mouseLocationOutsideOfEventStream] })
                    .unwrap_or_else(|| unsafe { event.locationInWindow() })
            } else {
                unsafe { event.locationInWindow() }
            };
            let view_point = self.convertPoint_fromView(window_point, None);
            let bounds = self.bounds();
            if !view_point.x.is_finite()
                || !view_point.y.is_finite()
                || view_point.x < bounds.origin.x
                || view_point.y < bounds.origin.y
                || view_point.x > bounds.origin.x + bounds.size.width
                || view_point.y > bounds.origin.y + bounds.size.height
            {
                return;
            }

            let id = self.window().id();
            QUICK_LOOK.set(Some((id, view_point.x as f64, view_point.y as f64)));
            let logical = LogicalPosition::new(view_point.x as f64, view_point.y as f64);
            let position: PhysicalPosition<f64> = logical.to_physical(self.scale_factor());
            self.update_modifiers(event, false);
            self.ivars()
                .last_mouse_location
                .set(Some(physical_position_key(position)));
            self.queue_event(WindowEvent::CursorMoved {
                device_id: DEVICE_ID,
                position,
            });
        }
    }
);

thread_local! {
    /// Rune: the mouse-down `NSEvent` AppKit asked `acceptsFirstMouse:` about and this view
    /// accepted, so `winit::platform::macos::current_event_is_first_mouse` can distinguish a click
    /// that brought an inactive window forward from an ordinary click after Cmd+Tab.
    static FIRST_MOUSE: Cell<Option<(NSEventType, isize, u64)>> = const { Cell::new(None) };
    /// Rune: pending macOS `quickLookWithEvent:` request `(window_id, x_pt, y_pt)` in `WinitView`
    /// top-down logical points, consumed once by `winit::platform::macos::take_quick_look`.
    static QUICK_LOOK: Cell<Option<(super::WindowId, f64, f64)>> = const { Cell::new(None) };
}

fn first_mouse_key(event: &NSEvent) -> Option<(NSEventType, isize, u64)> {
    // SAFETY: `event` is a live `NSEvent` on the main thread.
    let ty = unsafe { event.r#type() };
    matches!(
        ty,
        NSEventType::LeftMouseDown | NSEventType::RightMouseDown | NSEventType::OtherMouseDown
    )
    .then(|| {
        // SAFETY: `windowNumber` and `timestamp` are valid on every `NSEvent`.
        unsafe { (ty, event.windowNumber(), event.timestamp().to_bits()) }
    })
}

pub(crate) fn current_event_is_first_mouse() -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let Some(event) = NSApplication::sharedApplication(mtm).currentEvent() else {
        return false;
    };
    let Some(key) = first_mouse_key(&event) else {
        return false;
    };
    FIRST_MOUSE.get() == Some(key)
}

pub(crate) fn take_quick_look(window_id: super::WindowId) -> Option<(f64, f64)> {
    if MainThreadMarker::new().is_none() {
        return None;
    }
    match QUICK_LOOK.get() {
        Some((id, x, y)) if id == window_id => {
            QUICK_LOOK.set(None);
            Some((x, y))
        },
        _ => None,
    }
}

impl WinitView {
    pub(super) fn new(
        app_delegate: &ApplicationDelegate,
        window: &WinitWindow,
        accepts_first_mouse: bool,
        option_as_alt: OptionAsAlt,
    ) -> Retained<Self> {
        let mtm = MainThreadMarker::from(window);
        let this = mtm.alloc().set_ivars(ViewState {
            app_delegate: app_delegate.retain(),
            cursor_state: Default::default(),
            last_mouse_location: Cell::new(None),
            ime_position: Default::default(),
            ime_size: Default::default(),
            modifiers: Default::default(),
            phys_modifiers: Default::default(),
            tracking_rect: Default::default(),
            ime: Default::default(),
            input_source: Default::default(),
            ime_allowed: Default::default(),
            input_context: Default::default(),
            marked_text: Default::default(),
            key_commands: Default::default(),
            accepts_first_mouse,
            _ns_window: WeakId::new(&window.retain()),
            option_as_alt: Cell::new(option_as_alt),
        });
        let this: Retained<Self> = unsafe { msg_send_id![super(this), init] };

        this.setPostsFrameChangedNotifications(true);
        let notification_center = unsafe { NSNotificationCenter::defaultCenter() };
        unsafe {
            notification_center.addObserver_selector_name_object(
                &this,
                sel!(frameDidChange:),
                Some(NSViewFrameDidChangeNotification),
                Some(&this),
            )
        }

        // Keep delivering `mouseMoved:` to `WinitView` even when a hosted child `NSView`
        // (for example `WKWebView` or `NSTextField`) becomes the window's first responder and
        // swallows responder-chain `mouseMoved:` events.
        let tracking_area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::ZERO,
                mouse_moved_tracking_options(),
                Some(&this),
                None,
            )
        };
        unsafe { this.addTrackingArea(&tracking_area) };

        // The input source is not read here: making the view's input context and asking the
        // keyboard's input source took about 8,500 µs of a first window's creation. It is
        // compared only while the IME is enabled (`keyDown:`), and `setMarkedText:` reads it
        // as the IME becomes enabled.

        this
    }

    fn window(&self) -> Retained<WinitWindow> {
        // TODO: Simply use `window` property on `NSView`.
        // That only returns a window _after_ the view has been attached though!
        // (which is incompatible with `frameDidChange:`)
        //
        // unsafe { msg_send_id![self, window] }
        self.ivars()._ns_window.load().expect("view to have a window")
    }

    fn queue_event(&self, event: WindowEvent) {
        self.ivars().app_delegate.maybe_queue_window_event(self.window().id(), event);
    }

    fn scale_factor(&self) -> f64 {
        self.window().backingScaleFactor() as f64
    }

    fn with_ime<R>(&self, f: impl FnOnce(&mut MacosIme) -> R) -> R {
        let mut ime = self.ivars().ime.get();
        let out = f(&mut ime);
        self.ivars().ime.set(ime);
        out
    }

    fn is_ime_enabled(&self) -> bool {
        self.ivars().ime.get().is_enabled()
    }

    fn super_input_context(&self) -> Option<Retained<NSTextInputContext>> {
        // SAFETY: `WinitView` inherits from `NSView`; calling `-[NSView inputContext]` on the
        // main thread lazily creates and returns AppKit's `NSTextInputContext` (or `nil`).
        let context: Option<Retained<NSTextInputContext>> =
            unsafe { msg_send_id![super(self), inputContext] };
        if context.is_some() {
            let mut gate = self.ivars().input_context.get();
            gate.mark_created();
            self.ivars().input_context.set(gate);
        }
        context
    }

    fn existing_input_context(&self) -> Option<Retained<NSTextInputContext>> {
        if !self.ivars().input_context.get().is_created() {
            return None;
        }
        // SAFETY: `super_input_context` already created `NSView`'s cached `NSTextInputContext`.
        unsafe { msg_send_id![super(self), inputContext] }
    }

    fn is_active_first_responder(&self) -> bool {
        // Use the live hosting `NSWindow` (`NSView::window`) rather than `_ns_window` so both
        // ordinary windows and adopted `NSPanel` overlays/launchers activate their context.
        let Some(window) = NSView::window(self) else {
            return false;
        };
        if !window.isKeyWindow() {
            return false;
        }
        window.firstResponder().is_some_and(|responder| *responder == ***self)
    }

    fn current_input_source(&self) -> String {
        self.inputContext()
            .and_then(|input_context| input_context.selectedKeyboardInputSource())
            .map(|input_source| input_source.to_string())
            .unwrap_or_default()
    }

    pub(super) fn cursor_icon(&self) -> Retained<NSCursor> {
        self.ivars().cursor_state.borrow().cursor.clone()
    }

    pub(super) fn set_cursor_icon(&self, icon: Retained<NSCursor>) {
        let mut cursor_state = self.ivars().cursor_state.borrow_mut();
        cursor_state.cursor = icon;
    }

    /// Set whether the cursor should be visible or not.
    ///
    /// Returns whether the state changed.
    pub(super) fn set_cursor_visible(&self, visible: bool) -> bool {
        let mut cursor_state = self.ivars().cursor_state.borrow_mut();
        if visible != cursor_state.visible {
            cursor_state.visible = visible;
            true
        } else {
            false
        }
    }

    pub(super) fn set_ime_allowed(&self, ime_allowed: bool) {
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
            if action == InputContextAction::Activate {
                if let Some(input_context) = self.super_input_context() {
                    // SAFETY: main thread (`WinitView` is `MainThreadOnly`); `self` is the key
                    // window's active first responder, so activating its newly exposed context
                    // installs it as `NSTextInputContext.currentInputContext`.
                    unsafe { input_context.activate() };
                }
            }
            return;
        }

        // Clear markedText
        *self.ivars().marked_text.borrow_mut() = NSMutableAttributedString::new();

        if self.with_ime(MacosIme::disable) {
            self.queue_event(WindowEvent::Ime(Ime::Disabled));
        }

        if action == InputContextAction::DeactivateIfCurrent {
            if let Some(input_context) = self.existing_input_context() {
                let mtm = MainThreadMarker::from(self);
                let is_current = unsafe { NSTextInputContext::currentInputContext(mtm) }
                    .is_some_and(|current| current == input_context);
                if is_current {
                    // SAFETY: main thread; `input_context` is active and IME was disallowed.
                    unsafe { input_context.deactivate() };
                }
            }
        }
    }

    pub(super) fn set_ime_cursor_area(&self, position: NSPoint, size: NSSize) {
        self.ivars().ime_position.set(position);
        self.ivars().ime_size.set(size);
        if let Some(input_context) = self.existing_input_context() {
            input_context.invalidateCharacterCoordinates();
        }
    }

    /// Reset modifiers and emit a synthetic ModifiersChanged event if deemed necessary.
    pub(super) fn reset_modifiers(&self) {
        if !self.ivars().modifiers.get().state().is_empty() {
            self.ivars().modifiers.set(Modifiers::default());
            self.queue_event(WindowEvent::ModifiersChanged(self.ivars().modifiers.get()));
        }
    }

    pub(super) fn set_option_as_alt(&self, value: OptionAsAlt) {
        self.ivars().option_as_alt.set(value)
    }

    pub(super) fn option_as_alt(&self) -> OptionAsAlt {
        self.ivars().option_as_alt.get()
    }

    /// Update modifiers if `event` has something different
    fn update_modifiers(&self, ns_event: &NSEvent, is_flags_changed_event: bool) {
        use ElementState::{Pressed, Released};

        let current_modifiers = event_mods(ns_event);
        let prev_modifiers = self.ivars().modifiers.get();
        self.ivars().modifiers.set(current_modifiers);

        // This function was called form the flagsChanged event, which is triggered
        // when the user presses/releases a modifier even if the same kind of modifier
        // has already been pressed.
        //
        // When flags changed event has key code of zero it means that event doesn't carry any key
        // event, thus we can't generate regular presses based on that. The `ModifiersChanged`
        // later will work though, since the flags are attached to the event and contain valid
        // information.
        'send_event: {
            if is_flags_changed_event && unsafe { ns_event.keyCode() } != 0 {
                let scancode = unsafe { ns_event.keyCode() };
                let physical_key = scancode_to_physicalkey(scancode as u32);

                let logical_key = code_to_key(physical_key, scancode);
                // Ignore processing of unknown modifiers because we can't determine whether
                // it was pressed or release reliably.
                //
                // Furthermore, sometimes normal keys are reported inside flagsChanged:, such as
                // when holding Caps Lock while pressing another key, see:
                // https://github.com/alacritty/alacritty/issues/8268
                let Some(event_modifier) = key_to_modifier(&logical_key) else {
                    break 'send_event;
                };

                let mut event = KeyEvent {
                    location: code_to_location(physical_key),
                    logical_key: logical_key.clone(),
                    physical_key,
                    repeat: false,
                    // We'll correct this later.
                    state: Pressed,
                    text: None,
                    platform_specific: KeyEventExtra {
                        text_with_all_modifiers: None,
                        key_without_modifiers: logical_key.clone(),
                    },
                };

                let location_mask = ModLocationMask::from_location(event.location);

                let mut phys_mod_state = self.ivars().phys_modifiers.borrow_mut();
                let phys_mod =
                    phys_mod_state.entry(logical_key).or_insert(ModLocationMask::empty());

                let is_active = current_modifiers.state().contains(event_modifier);
                let mut events = VecDeque::with_capacity(2);

                // There is no API for getting whether the button was pressed or released
                // during this event. For this reason we have to do a bit of magic below
                // to come up with a good guess whether this key was pressed or released.
                // (This is not trivial because there are multiple buttons that may affect
                // the same modifier)
                if !is_active {
                    event.state = Released;
                    if phys_mod.contains(ModLocationMask::LEFT) {
                        let mut event = event.clone();
                        event.location = KeyLocation::Left;
                        event.physical_key = get_left_modifier_code(&event.logical_key).into();
                        events.push_back(WindowEvent::KeyboardInput {
                            device_id: DEVICE_ID,
                            event,
                            is_synthetic: false,
                        });
                    }
                    if phys_mod.contains(ModLocationMask::RIGHT) {
                        event.location = KeyLocation::Right;
                        event.physical_key = get_right_modifier_code(&event.logical_key).into();
                        events.push_back(WindowEvent::KeyboardInput {
                            device_id: DEVICE_ID,
                            event,
                            is_synthetic: false,
                        });
                    }
                    *phys_mod = ModLocationMask::empty();
                } else {
                    if *phys_mod == location_mask {
                        // Here we hit a contradiction:
                        // The modifier state was "changed" to active,
                        // yet the only pressed modifier key was the one that we
                        // just got a change event for.
                        // This seemingly means that the only pressed modifier is now released,
                        // but at the same time the modifier became active.
                        //
                        // But this scenario is possible if we released modifiers
                        // while the application was not in focus. (Because we don't
                        // get informed of modifier key events while the application
                        // is not focused)

                        // In this case we prioritize the information
                        // about the current modifier state which means
                        // that the button was pressed.
                        event.state = Pressed;
                    } else {
                        phys_mod.toggle(location_mask);
                        let is_pressed = phys_mod.contains(location_mask);
                        event.state = if is_pressed { Pressed } else { Released };
                    }

                    events.push_back(WindowEvent::KeyboardInput {
                        device_id: DEVICE_ID,
                        event,
                        is_synthetic: false,
                    });
                }

                drop(phys_mod_state);

                for event in events {
                    self.queue_event(event);
                }
            }
        }

        if prev_modifiers == current_modifiers {
            return;
        }

        self.queue_event(WindowEvent::ModifiersChanged(self.ivars().modifiers.get()));
    }

    /// Rune: finish active marked text on mouse-down before dispatching the click, keeping
    /// lazy `NSTextInputContext` untouched when nothing is marked. Forwards the event to
    /// `-[NSTextInputContext handleEvent:]` and falls back to `discardMarkedText` when the
    /// input method leaves marked text open (for example dead keys, right/other clicks, or
    /// IMEs that see `characterIndexForPoint:` returning 0 inside the marked range).
    fn finish_marked_text_on_mouse_down(&self, event: &NSEvent) {
        let has_marked = self.ivars().marked_text.borrow().length() > 0;
        if !self.with_ime(|ime| ime.begin_mouse_down(has_marked)) {
            return;
        }
        let mut fallback = self.ivars().marked_text.borrow().string().to_string();
        if let Some(input_context) = self.existing_input_context() {
            // SAFETY: main thread (`WinitView` is `MainThreadOnly`); `event` is a live AppKit
            // mouse-down `NSEvent`, and no `RefCell` borrow on `self.ivars()` is held across
            // the synchronous callback into `NSTextInputContext`.
            let _handled: objc2::runtime::Bool =
                unsafe { objc2::msg_send![&*input_context, handleEvent: event] };
            if self.ivars().marked_text.borrow().length() > 0 {
                fallback = self.ivars().marked_text.borrow().string().to_string();
                input_context.discardMarkedText();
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

    fn mouse_click(&self, event: &NSEvent, button_state: ElementState) {
        let button = mouse_button(event);

        self.update_modifiers(event, false);

        self.queue_event(WindowEvent::MouseInput {
            device_id: DEVICE_ID,
            state: button_state,
            button,
        });
    }

    fn mouse_motion(&self, event: &NSEvent) {
        self.mouse_motion_inner(event, false);
    }

    fn mouse_motion_if_changed(&self, event: &NSEvent) {
        self.mouse_motion_inner(event, true);
    }

    fn mouse_motion_inner(&self, event: &NSEvent, dedup: bool) {
        let window_point = unsafe { event.locationInWindow() };
        let view_point = self.convertPoint_fromView(window_point, None);
        let frame = self.frame();

        if view_point.x.is_sign_negative()
            || view_point.y.is_sign_negative()
            || view_point.x > frame.size.width
            || view_point.y > frame.size.height
        {
            let mouse_buttons_down = unsafe { NSEvent::pressedMouseButtons() };
            if mouse_buttons_down == 0 {
                // Point is outside of the client area (view) and no buttons are pressed
                return;
            }
        }

        let position: PhysicalPosition<f64> =
            LogicalPosition::new(view_point.x, view_point.y).to_physical(self.scale_factor());
        if dedup
            && !should_emit_synthetic_mouse_motion(self.ivars().last_mouse_location.get(), position)
        {
            return;
        }

        self.update_modifiers(event, false);

        self.ivars()
            .last_mouse_location
            .set(Some(physical_position_key(position)));

        self.queue_event(WindowEvent::CursorMoved {
            device_id: DEVICE_ID,
            position,
        });
    }
}

/// Get the mouse button from the NSEvent.
fn mouse_button(event: &NSEvent) -> MouseButton {
    // The buttonNumber property only makes sense for the mouse events:
    // NSLeftMouse.../NSRightMouse.../NSOtherMouse...
    // For the other events, it's always set to 0.
    // MacOS only defines the left, right and middle buttons, 3..=31 are left as generic buttons,
    // but 3 and 4 are very commonly used as Back and Forward by hardware vendors and applications.
    match unsafe { event.buttonNumber() } {
        0 => MouseButton::Left,
        1 => MouseButton::Right,
        2 => MouseButton::Middle,
        3 => MouseButton::Back,
        4 => MouseButton::Forward,
        n => MouseButton::Other(n as u16),
    }
}

// NOTE: to get option as alt working we need to rewrite events
// we're getting from the operating system, which makes it
// impossible to provide such events as extra in `KeyEvent`.
fn replace_event(event: &NSEvent, option_as_alt: OptionAsAlt) -> Retained<NSEvent> {
    let ev_mods = event_mods(event).state;
    let ignore_alt_characters = match option_as_alt {
        OptionAsAlt::OnlyLeft if lalt_pressed(event) => true,
        OptionAsAlt::OnlyRight if ralt_pressed(event) => true,
        OptionAsAlt::Both if ev_mods.alt_key() => true,
        _ => false,
    } && !ev_mods.control_key()
        && !ev_mods.super_key();

    if ignore_alt_characters {
        let ns_chars = unsafe {
            event.charactersIgnoringModifiers().expect("expected characters to be non-null")
        };

        unsafe {
            NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                event.r#type(),
                event.locationInWindow(),
                event.modifierFlags(),
                event.timestamp(),
                event.windowNumber(),
                None,
                &ns_chars,
                &ns_chars,
                event.isARepeat(),
                event.keyCode(),
            )
            .unwrap()
        }
    } else {
        event.copy()
    }
}

/// Rune: a marked text's clauses, byte ranges with whether each is the one being converted: one
/// per run of `NSMarkedClauseSegment` (or of the underline when an input method sets no
/// segments), the target the one with a thick underline.
fn marked_clauses(string: &NSAttributedString) -> Vec<(std::ops::Range<usize>, bool)> {
    let text = string.string();
    let utf8 = text.to_string();
    let len = text.length();
    let (segment, underline) = (NSString::from_str("NSMarkedClauseSegment"), NSString::from_str("NSUnderline"));
    let attribute = |key: &NSString, at: NSUInteger, range: &mut NSRange| -> Option<Retained<AnyObject>> {
        // SAFETY: `at` is inside the string; `range` is a valid out-parameter.
        unsafe { msg_send_id![string, attribute: key, atIndex: at, effectiveRange: range as *mut NSRange] }
    };
    let mut probe = NSRange::new(0, 0);
    let by = if len > 0 && attribute(&segment, 0, &mut probe).is_some() { &segment } else { &underline };
    let mut out = Vec::new();
    let mut at = 0;
    while at < len {
        let mut run = NSRange::new(0, 0);
        let _ = attribute(by, at, &mut run);
        let end = (run.location + run.length).clamp(at + 1, len);
        let mut ignored = NSRange::new(0, 0);
        // NSUnderlineStyleThick is 2; an input method marks the clause being converted with it.
        let style: isize = attribute(&underline, at, &mut ignored).map_or(0, |v| unsafe { objc2::msg_send![&*v, integerValue] });
        out.push((super::ime_text::byte_of(&utf8, at)..super::ime_text::byte_of(&utf8, end), style & 0xF >= 2));
        at = end;
    }
    out
}

/// Width (in points) of AppKit's inner `NSThemeFrame` edge-resize hit zone on titled, resizable
/// macOS windows. Non-default visible cursor rects are inset by this margin so a flush-edge
/// cursor (`IBeam`, `Pointer`, divider, etc.) does not mask `NSThemeFrame`'s resize cursor.
const MACOS_RESIZE_EDGE_INSET: f64 = 4.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CursorRectKind {
    Invisible,
    Custom,
}

/// Returns `(inset_edges, inset_top)` for a hosting `NSWindow`'s style mask.
///
/// Only titled, resizable windows outside native full screen have `NSThemeFrame` inner
/// edge-resize cursor rects, and the content view meets the outer top edge only when
/// `FullSizeContentView` is set.
fn cursor_rect_inset_flags(mask: NSWindowStyleMask) -> (bool, bool) {
    let resizable_frame = mask.contains(NSWindowStyleMask::Titled)
        && mask.contains(NSWindowStyleMask::Resizable)
        && !mask.contains(NSWindowStyleMask::FullScreen);
    (resizable_frame, resizable_frame && mask.contains(NSWindowStyleMask::FullSizeContentView))
}

/// Computes the cursor rect (if any) `WinitView::reset_cursor_rects` should register.
///
/// `WinitView::isFlipped` returns `true`, so `bounds.origin.y` is the top edge and
/// `bounds.origin.y + bounds.size.height` is the bottom edge.
fn cursor_rect_action(
    visible: bool,
    is_default_arrow: bool,
    bounds: NSRect,
    inset_edges: bool,
    inset_top: bool,
) -> Option<(CursorRectKind, NSRect)> {
    if !visible {
        return Some((CursorRectKind::Invisible, bounds));
    }
    if is_default_arrow {
        return None;
    }
    let rect = if inset_edges {
        let inset = MACOS_RESIZE_EDGE_INSET;
        let top = if inset_top { inset } else { 0.0 };
        let width = bounds.size.width - inset * 2.0;
        let height = bounds.size.height - top - inset;
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return None;
        }
        NSRect::new(
            NSPoint::new(bounds.origin.x + inset, bounds.origin.y + top),
            NSSize::new(width, height),
        )
    } else {
        bounds
    };
    Some((CursorRectKind::Custom, rect))
}

fn mouse_moved_tracking_options() -> NSTrackingAreaOptions {
    NSTrackingAreaOptions::NSTrackingMouseMoved
        | NSTrackingAreaOptions::NSTrackingActiveAlways
        | NSTrackingAreaOptions::NSTrackingInVisibleRect
}

#[inline]
fn physical_position_key(position: PhysicalPosition<f64>) -> (u64, u64) {
    (position.x.to_bits(), position.y.to_bits())
}

#[inline]
fn should_emit_synthetic_mouse_motion(
    last_location: Option<(u64, u64)>,
    position: PhysicalPosition<f64>,
) -> bool {
    last_location != Some(physical_position_key(position))
}

#[allow(non_upper_case_globals)]
fn scroll_wheel_phase(momentum_phase: NSEventPhase, phase: NSEventPhase) -> TouchPhase {
    match momentum_phase {
        NSEventPhase::MayBegin | NSEventPhase::Began => TouchPhase::Started,
        NSEventPhase::Ended => TouchPhase::Ended,
        NSEventPhase::Cancelled => TouchPhase::Cancelled,
        _ => match phase {
            NSEventPhase::MayBegin | NSEventPhase::Began => TouchPhase::Started,
            NSEventPhase::Ended => TouchPhase::Ended,
            NSEventPhase::Cancelled => TouchPhase::Cancelled,
            _ => TouchPhase::Moved,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
    }

    #[test]
    fn default_visible_arrow_omits_cursor_rect() {
        let bounds = rect(0.0, 0.0, 800.0, 600.0);
        assert_eq!(cursor_rect_action(true, true, bounds, false, false), None);
        assert_eq!(cursor_rect_action(true, true, bounds, true, false), None);
        assert_eq!(cursor_rect_action(true, true, bounds, true, true), None);
    }

    #[test]
    fn hidden_cursor_keeps_full_bounds_even_for_arrow_or_resizable_frame() {
        let bounds = rect(0.0, 0.0, 800.0, 600.0);
        assert_eq!(
            cursor_rect_action(false, true, bounds, true, true),
            Some((CursorRectKind::Invisible, bounds)),
        );
        assert_eq!(
            cursor_rect_action(false, false, bounds, true, true),
            Some((CursorRectKind::Invisible, bounds)),
        );
    }

    #[test]
    fn custom_visible_cursor_respects_resize_edge_insets() {
        let bounds = rect(0.0, 0.0, 800.0, 600.0);
        assert_eq!(
            cursor_rect_action(true, false, bounds, false, false),
            Some((CursorRectKind::Custom, bounds)),
        );
        // Standard titled resizable window (content below titlebar): inset left/right/bottom.
        assert_eq!(
            cursor_rect_action(true, false, bounds, true, false),
            Some((CursorRectKind::Custom, rect(4.0, 0.0, 792.0, 596.0))),
        );
        // FullSizeContentView titled resizable window (flipped y=0 at top): inset all four sides.
        assert_eq!(
            cursor_rect_action(true, false, bounds, true, true),
            Some((CursorRectKind::Custom, rect(4.0, 4.0, 792.0, 592.0))),
        );
        assert_eq!(
            cursor_rect_action(true, false, rect(10.0, 20.0, 200.0, 100.0), true, true),
            Some((CursorRectKind::Custom, rect(14.0, 24.0, 192.0, 92.0))),
        );
        // Too-small or non-finite bounds omit the cursor rect rather than registering a negative one.
        assert_eq!(cursor_rect_action(true, false, rect(0.0, 0.0, 8.0, 100.0), true, true), None);
        assert_eq!(cursor_rect_action(true, false, rect(0.0, 0.0, 100.0, 8.0), true, true), None);
        assert_eq!(cursor_rect_action(true, false, rect(0.0, 0.0, 100.0, 4.0), true, false), None);
        assert_eq!(
            cursor_rect_action(true, false, rect(0.0, 0.0, f64::NAN, 100.0), true, true),
            None,
        );
        assert_eq!(
            cursor_rect_action(true, false, rect(0.0, 0.0, f64::INFINITY, 100.0), true, true),
            None,
        );
    }

    #[test]
    fn inset_flags_match_ns_window_style_mask() {
        let titled_resizable = NSWindowStyleMask::Titled | NSWindowStyleMask::Resizable;
        assert_eq!(cursor_rect_inset_flags(titled_resizable), (true, false));
        assert_eq!(
            cursor_rect_inset_flags(titled_resizable | NSWindowStyleMask::FullSizeContentView),
            (true, true),
        );
        assert_eq!(
            cursor_rect_inset_flags(
                titled_resizable
                    | NSWindowStyleMask::FullSizeContentView
                    | NSWindowStyleMask::FullScreen
            ),
            (false, false),
        );
        assert_eq!(
            cursor_rect_inset_flags(
                NSWindowStyleMask::Titled | NSWindowStyleMask::FullSizeContentView
            ),
            (false, false),
        );
        assert_eq!(
            cursor_rect_inset_flags(NSWindowStyleMask::Borderless | NSWindowStyleMask::Resizable),
            (false, false),
        );
    }

    #[test]
    fn scroll_wheel_phase_preserves_cancelled_for_touch_and_momentum() {
        assert_eq!(scroll_wheel_phase(NSEventPhase::None, NSEventPhase::MayBegin), TouchPhase::Started);
        assert_eq!(scroll_wheel_phase(NSEventPhase::None, NSEventPhase::Began), TouchPhase::Started);
        assert_eq!(scroll_wheel_phase(NSEventPhase::None, NSEventPhase::Changed), TouchPhase::Moved);
        assert_eq!(scroll_wheel_phase(NSEventPhase::None, NSEventPhase::Stationary), TouchPhase::Moved);
        assert_eq!(scroll_wheel_phase(NSEventPhase::None, NSEventPhase::None), TouchPhase::Moved);
        assert_eq!(scroll_wheel_phase(NSEventPhase::None, NSEventPhase::Ended), TouchPhase::Ended);
        assert_eq!(scroll_wheel_phase(NSEventPhase::None, NSEventPhase::Cancelled), TouchPhase::Cancelled);
        assert_eq!(scroll_wheel_phase(NSEventPhase::Began, NSEventPhase::None), TouchPhase::Started);
        assert_eq!(scroll_wheel_phase(NSEventPhase::MayBegin, NSEventPhase::None), TouchPhase::Started);
        assert_eq!(scroll_wheel_phase(NSEventPhase::Changed, NSEventPhase::None), TouchPhase::Moved);
        assert_eq!(scroll_wheel_phase(NSEventPhase::Ended, NSEventPhase::None), TouchPhase::Ended);
        assert_eq!(scroll_wheel_phase(NSEventPhase::Cancelled, NSEventPhase::None), TouchPhase::Cancelled);
        assert_eq!(scroll_wheel_phase(NSEventPhase::Cancelled, NSEventPhase::Ended), TouchPhase::Cancelled);
        assert_eq!(scroll_wheel_phase(NSEventPhase::Ended, NSEventPhase::Cancelled), TouchPhase::Ended);
    }

    #[test]
    fn synthetic_mouse_motion_skips_only_exact_cached_location() {
        let p0 = PhysicalPosition::new(241.0, 680.5);
        let p1 = PhysicalPosition::new(242.0, 680.5);
        let p2 = PhysicalPosition::new(241.0, 681.0);

        assert!(should_emit_synthetic_mouse_motion(None, p0));
        let cached = Some(physical_position_key(p0));
        assert!(!should_emit_synthetic_mouse_motion(cached, p0));
        assert!(should_emit_synthetic_mouse_motion(cached, p1));
        assert!(should_emit_synthetic_mouse_motion(cached, p2));
        // Clearing on cursor enter/exit, frame resize, or backing scale change re-enables emit.
        assert!(should_emit_synthetic_mouse_motion(None, p0));
    }

    #[test]
    fn mouse_moved_tracking_options_tracks_visible_rect_always() {
        let opts = mouse_moved_tracking_options();
        assert!(opts.contains(NSTrackingAreaOptions::NSTrackingMouseMoved));
        assert!(opts.contains(NSTrackingAreaOptions::NSTrackingActiveAlways));
        assert!(opts.contains(NSTrackingAreaOptions::NSTrackingInVisibleRect));
        assert!(!opts.contains(NSTrackingAreaOptions::NSTrackingActiveWhenFirstResponder));
    }
}
