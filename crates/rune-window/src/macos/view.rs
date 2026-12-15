//! macOS `RuneView` (`NSView` subclass): input, gestures, cursor rects, first-mouse, Quick Look.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ptr;

use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, Sel};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send,
    sel,
};
use objc2_app_kit::{
    NSApplication, NSCursor, NSEvent, NSEventPhase, NSEventType, NSResponder, NSTextInputClient,
    NSTextInputContext, NSTrackingArea, NSTrackingRectTag, NSView,
    NSViewFrameDidChangeNotification,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSAttributedStringKey, NSMutableAttributedString, NSNotification,
    NSNotificationCenter, NSObject, NSPoint, NSRange, NSRect, NSSize, NSUInteger,
};

use super::DEVICE_ID;
use super::app::RuneApplicationDelegate;
use super::cursor::{default_cursor, invisible_cursor};
use super::gestures::{
    CursorRectKind, PHASE_BEGAN, PHASE_CANCELLED, PHASE_CHANGED, PHASE_ENDED, PHASE_MAY_BEGIN,
    PHASE_NONE, PHASE_STATIONARY, cursor_rect_action, cursor_rect_inset_flags, gesture_phase,
    mouse_moved_tracking_options, physical_position_key, scroll_wheel_phase,
    should_emit_synthetic_mouse_motion, swipe_button,
};
use super::keyboard::{ModLocationMask, create_key_event, event_mods};
use super::view_ime::{LazyInputContext, MacosIme};
use super::window::RuneWindow;
use crate::dpi::{LogicalPosition, LogicalSize};
use crate::event::{
    DeviceEvent, ElementState, Modifiers, MouseButton, MouseScrollDelta, WindowEvent,
};
use crate::keyboard::Key;
use crate::platform::macos::{OptionAsAlt, hooks};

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

#[derive(Debug)]
pub(crate) struct ViewState {
    app_delegate: Retained<RuneApplicationDelegate>,
    cursor_state: RefCell<CursorState>,
    last_mouse_location: Cell<Option<(u64, u64)>>,
    pub(crate) ime_position: Cell<NSPoint>,
    pub(crate) ime_size: Cell<NSSize>,
    modifiers: Cell<Modifiers>,
    phys_modifiers: RefCell<HashMap<Key, ModLocationMask>>,
    tracking_rect: Cell<Option<NSTrackingRectTag>>,
    pub(crate) ime: Cell<MacosIme>,
    pub(crate) input_source: RefCell<String>,
    pub(crate) ime_allowed: Cell<bool>,
    pub(crate) input_context: Cell<LazyInputContext>,
    pub(crate) marked_text: RefCell<Retained<NSMutableAttributedString>>,
    pub(crate) key_commands: RefCell<Vec<String>>,
    accepts_first_mouse: bool,
    ns_window: Weak<RuneWindow>,
    option_as_alt: Cell<OptionAsAlt>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RuneView"]
    #[ivars = ViewState]
    #[derive(Debug)]
    pub(crate) struct RuneView;

    impl RuneView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(viewDidMoveToWindow))]
        fn view_did_move_to_window(&self) {
            self.ivars().last_mouse_location.set(None);
            self.reset_tracking_rect();
        }

        #[unsafe(method(frameDidChange:))]
        fn frame_did_change(&self, _notification: Option<&NSNotification>) {
            self.ivars().last_mouse_location.set(None);
            self.reset_tracking_rect();
            let rect = self.frame();
            let logical = LogicalSize::new(rect.size.width, rect.size.height);
            let physical = logical.to_physical::<u32>(self.scale_factor());
            self.queue_event(WindowEvent::Resized(physical));
        }

        #[unsafe(method(viewDidChangeBackingProperties))]
        fn view_did_change_backing_properties(&self) {
            self.ivars().last_mouse_location.set(None);
            // SAFETY: Forwarding to `NSView::viewDidChangeBackingProperties`.
            let _: () = unsafe { msg_send![super(self), viewDidChangeBackingProperties] };
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _rect: NSRect) {
            if let Some(window) = self.ivars().ns_window.load() {
                self.ivars().app_delegate.handle_redraw(window.id());
            }
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method_id(inputContext))]
        fn input_context(&self) -> Option<Retained<NSTextInputContext>> {
            let has_marked = self.ivars().marked_text.borrow().length() > 0;
            if self
                .ivars()
                .input_context
                .get()
                .should_expose(self.ivars().ime_allowed.get(), has_marked)
            {
                self.super_input_context()
            } else {
                None
            }
        }

        #[unsafe(method_id(touchBar))]
        fn touch_bar(&self) -> Option<Retained<NSObject>> {
            None
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            let bounds = self.bounds();
            let cursor_state = self.ivars().cursor_state.borrow();
            let is_default_arrow = cursor_state.visible && cursor_state.cursor == default_cursor();
            let (inset_edges, inset_top) = if cursor_state.visible && !is_default_arrow {
                NSView::window(self)
                    .map_or((false, false), |w| cursor_rect_inset_flags(w.styleMask()))
            } else {
                (false, false)
            };
            match cursor_rect_action(
                cursor_state.visible,
                is_default_arrow,
                bounds,
                inset_edges,
                inset_top,
            ) {
                None => {}
                Some((CursorRectKind::Invisible, rect)) => {
                    self.addCursorRect_cursor(rect, &invisible_cursor());
                }
                Some((CursorRectKind::Custom, rect)) => {
                    self.addCursorRect_cursor(rect, &cursor_state.cursor);
                }
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            self.ime_handle_key_down(event);
        }

        #[unsafe(method(keyUp:))]
        fn key_up(&self, event: &NSEvent) {
            self.ime_handle_key_up(event);
        }

        #[unsafe(method(flagsChanged:))]
        fn flags_changed(&self, event: &NSEvent) {
            let _ = crate::platform::macos::take_key_commands(self.window().id());
            self.update_modifiers(event, true);
        }

        #[unsafe(method(insertTab:))]
        fn insert_tab(&self, _sender: Option<&AnyObject>) {
            let window = self.window();
            if let Some(first_responder) = window.firstResponder()
                && *first_responder == ***self
            {
                window.selectNextKeyView(Some(self));
            }
        }

        #[unsafe(method(insertBacktab:))]
        fn insert_back_tab(&self, _sender: Option<&AnyObject>) {
            let window = self.window();
            if let Some(first_responder) = window.firstResponder()
                && *first_responder == ***self
            {
                window.selectPreviousKeyView(Some(self));
            }
        }

        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, _sender: Option<&AnyObject>) {
            let mtm = MainThreadMarker::from(self);
            let Some(event) = NSApplication::sharedApplication(mtm).currentEvent() else {
                return;
            };
            self.update_modifiers(&event, false);
            let key_event = create_key_event(&event, true, event.isARepeat());
            self.queue_event(WindowEvent::KeyboardInput {
                device_id: DEVICE_ID,
                event: key_event,
                is_synthetic: false,
            });
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.ime_finish_marked_text_on_mouse_down(event);
            self.mouse_motion(event);
            self.mouse_click(event, ElementState::Pressed);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            self.mouse_motion(event);
            self.mouse_click(event, ElementState::Released);
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            self.ime_finish_marked_text_on_mouse_down(event);
            self.mouse_motion(event);
            self.mouse_click(event, ElementState::Pressed);
        }

        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, event: &NSEvent) {
            self.mouse_motion(event);
            self.mouse_click(event, ElementState::Released);
        }

        #[unsafe(method(otherMouseDown:))]
        fn other_mouse_down(&self, event: &NSEvent) {
            self.ime_finish_marked_text_on_mouse_down(event);
            self.mouse_motion(event);
            self.mouse_click(event, ElementState::Pressed);
        }

        #[unsafe(method(otherMouseUp:))]
        fn other_mouse_up(&self, event: &NSEvent) {
            self.mouse_motion(event);
            self.mouse_click(event, ElementState::Released);
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            self.mouse_motion(event);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            self.mouse_motion(event);
        }

        #[unsafe(method(rightMouseDragged:))]
        fn right_mouse_dragged(&self, event: &NSEvent) {
            self.mouse_motion(event);
        }

        #[unsafe(method(otherMouseDragged:))]
        fn other_mouse_dragged(&self, event: &NSEvent) {
            self.mouse_motion(event);
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            self.ivars().last_mouse_location.set(None);
            self.queue_event(WindowEvent::CursorEntered { device_id: DEVICE_ID });
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.ivars().last_mouse_location.set(None);
            self.queue_event(WindowEvent::CursorLeft { device_id: DEVICE_ID });
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            self.mouse_motion_if_changed(event);
            let (x, y) = (event.scrollingDeltaX(), event.scrollingDeltaY());
            let delta = if event.hasPreciseScrollingDeltas() {
                let phys = LogicalPosition::new(x, y).to_physical(self.scale_factor());
                MouseScrollDelta::PixelDelta(phys)
            } else {
                MouseScrollDelta::LineDelta(x as f32, y as f32)
            };
            let phase = scroll_wheel_phase(event.momentumPhase(), event.phase());
            self.update_modifiers(event, false);
            if self.ivars().app_delegate.allows_device_events() {
                self.ivars().app_delegate.maybe_queue_device_event(DeviceEvent::MouseWheel { delta });
            }
            self.queue_event(WindowEvent::MouseWheel { device_id: DEVICE_ID, delta, phase });
        }

        #[unsafe(method(magnifyWithEvent:))]
        fn magnify_with_event(&self, event: &NSEvent) {
            self.mouse_motion_if_changed(event);
            self.update_modifiers(event, false);
            let Some(phase) = gesture_phase(event.phase()) else {
                return;
            };
            self.queue_event(WindowEvent::PinchGesture {
                device_id: DEVICE_ID,
                delta: event.magnification(),
                phase,
            });
        }

        #[unsafe(method(smartMagnifyWithEvent:))]
        fn smart_magnify_with_event(&self, event: &NSEvent) {
            self.mouse_motion_if_changed(event);
            self.update_modifiers(event, false);
            self.queue_event(WindowEvent::DoubleTapGesture { device_id: DEVICE_ID });
        }

        #[unsafe(method(rotateWithEvent:))]
        fn rotate_with_event(&self, event: &NSEvent) {
            self.mouse_motion_if_changed(event);
            self.update_modifiers(event, false);
            let Some(phase) = gesture_phase(event.phase()) else {
                return;
            };
            self.queue_event(WindowEvent::RotationGesture {
                device_id: DEVICE_ID,
                delta: event.rotation(),
                phase,
            });
        }

        #[unsafe(method(swipeWithEvent:))]
        fn swipe_with_event(&self, event: &NSEvent) {
            const _: () = {
                assert!(PHASE_NONE == NSEventPhase::None.0 as u64);
                assert!(PHASE_BEGAN == NSEventPhase::Began.0 as u64);
                assert!(PHASE_STATIONARY == NSEventPhase::Stationary.0 as u64);
                assert!(PHASE_CHANGED == NSEventPhase::Changed.0 as u64);
                assert!(PHASE_ENDED == NSEventPhase::Ended.0 as u64);
                assert!(PHASE_CANCELLED == NSEventPhase::Cancelled.0 as u64);
                assert!(PHASE_MAY_BEGIN == NSEventPhase::MayBegin.0 as u64);
            };
            let Some(button) = swipe_button(event.deltaX(), event.deltaY(), event.phase().0 as u64)
            else {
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

        #[unsafe(method(pressureChangeWithEvent:))]
        fn pressure_change_with_event(&self, event: &NSEvent) {
            self.queue_event(WindowEvent::TouchpadPressure {
                device_id: DEVICE_ID,
                pressure: event.pressure(),
                stage: event.stage() as i64,
            });
        }

        #[unsafe(method(_wantsKeyDownForEvent:))]
        fn wants_key_down_for_event(&self, _event: &NSEvent) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, event: Option<&NSEvent>) -> bool {
            let accepts = self.ivars().accepts_first_mouse;
            super::gestures::record_first_mouse(if accepts { event } else { None });
            accepts
        }

        #[unsafe(method(quickLookWithEvent:))]
        fn quick_look_with_event(&self, event: &NSEvent) {
            let window_point: NSPoint = if event.r#type() == NSEventType::KeyDown {
                NSView::window(self)
                    // SAFETY: Live `NSWindow` on the main thread responding to `mouseLocationOutsideOfEventStream`.
                    .map(|w| unsafe { msg_send![&*w, mouseLocationOutsideOfEventStream] })
                    .unwrap_or_else(|| event.locationInWindow())
            } else {
                event.locationInWindow()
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
            hooks::set_quick_look(id, (view_point.x, view_point.y));
            let position = LogicalPosition::new(view_point.x, view_point.y)
                .to_physical::<f64>(self.scale_factor());
            self.update_modifiers(event, false);
            self.ivars().last_mouse_location.set(Some(physical_position_key(position)));
            self.queue_event(WindowEvent::CursorMoved { device_id: DEVICE_ID, position });
        }
    }

    unsafe impl NSTextInputClient for RuneView {
        #[unsafe(method(hasMarkedText))]
        fn has_marked_text(&self) -> bool {
            self.ime_has_marked_text()
        }

        #[unsafe(method(markedRange))]
        fn marked_range(&self) -> NSRange {
            self.ime_marked_range()
        }

        #[unsafe(method(selectedRange))]
        fn selected_range(&self) -> NSRange {
            self.ime_selected_range()
        }

        #[unsafe(method(setMarkedText:selectedRange:replacementRange:))]
        fn set_marked_text(
            &self,
            string: &AnyObject,
            selected_range: NSRange,
            replacement_range: NSRange,
        ) {
            self.ime_set_marked_text(string, selected_range, replacement_range);
        }

        #[unsafe(method(unmarkText))]
        fn unmark_text(&self) {
            self.ime_unmark_text();
        }

        #[unsafe(method_id(validAttributesForMarkedText))]
        fn valid_attributes_for_marked_text(&self) -> Retained<NSArray<NSAttributedStringKey>> {
            self.ime_valid_attributes()
        }

        #[unsafe(method_id(attributedSubstringForProposedRange:actualRange:))]
        fn attributed_substring_for_proposed_range(
            &self,
            range: NSRange,
            actual_range: *mut NSRange,
        ) -> Option<Retained<NSAttributedString>> {
            self.ime_attributed_substring(range, actual_range)
        }

        #[unsafe(method(characterIndexForPoint:))]
        fn character_index_for_point(&self, _point: NSPoint) -> NSUInteger {
            0
        }

        #[unsafe(method(firstRectForCharacterRange:actualRange:))]
        fn first_rect_for_character_range(
            &self,
            _range: NSRange,
            _actual_range: *mut NSRange,
        ) -> NSRect {
            self.ime_first_rect()
        }

        #[unsafe(method(insertText:replacementRange:))]
        fn insert_text(&self, string: &AnyObject, replacement_range: NSRange) {
            self.ime_insert_text(string, replacement_range);
        }

        #[unsafe(method(doCommandBySelector:))]
        fn do_command_by_selector(&self, command: Sel) {
            self.ime_do_command_by_selector(command);
        }
    }
);

impl RuneView {
    pub(crate) fn new(
        app_delegate: &RuneApplicationDelegate,
        window: &RuneWindow,
        accepts_first_mouse: bool,
        option_as_alt: OptionAsAlt,
    ) -> Retained<Self> {
        let mtm = MainThreadMarker::from(window);
        let this = mtm.alloc().set_ivars(ViewState {
            app_delegate: app_delegate.retain(),
            cursor_state: RefCell::default(),
            last_mouse_location: Cell::new(None),
            ime_position: Cell::new(NSPoint::ZERO),
            ime_size: Cell::new(NSSize::ZERO),
            modifiers: Cell::default(),
            phys_modifiers: RefCell::default(),
            tracking_rect: Cell::new(None),
            ime: Cell::default(),
            input_source: RefCell::default(),
            ime_allowed: Cell::new(false),
            input_context: Cell::default(),
            marked_text: RefCell::new(NSMutableAttributedString::new()),
            key_commands: RefCell::default(),
            accepts_first_mouse,
            ns_window: Weak::new(window),
            option_as_alt: Cell::new(option_as_alt),
        });
        // SAFETY: Designated `-[NSView init]` on freshly allocated `RuneView`.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };

        this.setPostsFrameChangedNotifications(true);
        let center = NSNotificationCenter::defaultCenter();
        // SAFETY: `frameDidChange:` matches `NSViewFrameDidChangeNotification` observer signature.
        unsafe {
            center.addObserver_selector_name_object(
                &this,
                sel!(frameDidChange:),
                Some(NSViewFrameDidChangeNotification),
                Some(&this),
            );
        }

        // SAFETY: Valid `NSTrackingArea` owned by `this` using `InVisibleRect`.
        let tracking_area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::ZERO,
                mouse_moved_tracking_options(),
                Some(&this),
                None,
            )
        };
        this.addTrackingArea(&tracking_area);
        this
    }

    fn reset_tracking_rect(&self) {
        if let Some(tag) = self.ivars().tracking_rect.take() {
            self.removeTrackingRect(tag);
        }
        let rect = self.frame();
        // SAFETY: Adding tracking rect owned by `self` on the main thread.
        let tag = unsafe {
            self.addTrackingRect_owner_userData_assumeInside(rect, self, ptr::null_mut(), false)
        };
        if tag != 0 {
            self.ivars().tracking_rect.set(Some(tag));
        }
    }

    pub(crate) fn window(&self) -> Retained<RuneWindow> {
        self.ivars().ns_window.load().expect("RuneView must have a RuneWindow")
    }

    pub(crate) fn queue_event(&self, event: WindowEvent) {
        self.ivars().app_delegate.maybe_queue_window_event(self.window().id(), event);
    }

    fn scale_factor(&self) -> f64 {
        self.window().backingScaleFactor()
    }

    pub(crate) fn with_ime<R>(&self, f: impl FnOnce(&mut MacosIme) -> R) -> R {
        let mut ime = self.ivars().ime.get();
        let out = f(&mut ime);
        self.ivars().ime.set(ime);
        out
    }

    pub(crate) fn is_ime_enabled(&self) -> bool {
        self.ivars().ime.get().is_enabled()
    }

    pub(crate) fn super_input_context(&self) -> Option<Retained<NSTextInputContext>> {
        // SAFETY: Calling `-[NSView inputContext]` on the main thread lazily instantiates it.
        let ctx: Option<Retained<NSTextInputContext>> = unsafe { msg_send![super(self), inputContext] };
        if ctx.is_some() {
            let mut gate = self.ivars().input_context.get();
            gate.mark_created();
            self.ivars().input_context.set(gate);
        }
        ctx
    }

    pub(crate) fn existing_input_context(&self) -> Option<Retained<NSTextInputContext>> {
        if !self.ivars().input_context.get().is_created() {
            return None;
        }
        // SAFETY: `super_input_context` already created `NSView`'s cached `NSTextInputContext`.
        unsafe { msg_send![super(self), inputContext] }
    }

    pub(crate) fn is_active_first_responder(&self) -> bool {
        let Some(window) = NSView::window(self) else {
            return false;
        };
        if !window.isKeyWindow() {
            return false;
        }
        window.firstResponder().is_some_and(|r| *r == ***self)
    }

    pub(crate) fn current_input_source(&self) -> String {
        self.inputContext()
            .and_then(|ctx| ctx.selectedKeyboardInputSource())
            .map(|src| src.to_string())
            .unwrap_or_default()
    }

    pub(crate) fn cursor_icon(&self) -> Retained<NSCursor> {
        self.ivars().cursor_state.borrow().cursor.clone()
    }

    pub(crate) fn set_cursor_icon(&self, icon: Retained<NSCursor>) {
        self.ivars().cursor_state.borrow_mut().cursor = icon;
    }

    pub(crate) fn set_cursor_visible(&self, visible: bool) -> bool {
        let mut state = self.ivars().cursor_state.borrow_mut();
        if visible != state.visible {
            state.visible = visible;
            true
        } else {
            false
        }
    }

    pub(crate) fn reset_modifiers(&self) {
        if !self.ivars().modifiers.get().state().is_empty() {
            self.ivars().modifiers.set(Modifiers::default());
            self.queue_event(WindowEvent::ModifiersChanged(Modifiers::default()));
        }
    }

    pub(crate) fn set_option_as_alt(&self, value: OptionAsAlt) {
        self.ivars().option_as_alt.set(value);
    }

    pub(crate) fn option_as_alt(&self) -> OptionAsAlt {
        self.ivars().option_as_alt.get()
    }

    pub(crate) fn update_modifiers(&self, ns_event: &NSEvent, is_flags_changed: bool) {
        let current = event_mods(ns_event);
        let prev = self.ivars().modifiers.get();
        self.ivars().modifiers.set(current);
        if is_flags_changed {
            let events = {
                let mut phys = self.ivars().phys_modifiers.borrow_mut();
                super::keyboard::flags_changed_key_events(ns_event, current, &mut phys)
            };
            for ev in events {
                self.queue_event(ev);
            }
        }
        if prev != current {
            self.queue_event(WindowEvent::ModifiersChanged(current));
        }
    }
    fn mouse_click(&self, event: &NSEvent, state: ElementState) {
        let button = match event.buttonNumber() {
            0 => MouseButton::Left,
            1 => MouseButton::Right,
            2 => MouseButton::Middle,
            3 => MouseButton::Back,
            4 => MouseButton::Forward,
            n => MouseButton::Other(n as u16),
        };
        self.update_modifiers(event, false);
        self.queue_event(WindowEvent::MouseInput { device_id: DEVICE_ID, state, button });
    }

    fn mouse_motion(&self, event: &NSEvent) {
        self.mouse_motion_inner(event, false);
    }

    pub(crate) fn mouse_motion_if_changed(&self, event: &NSEvent) {
        self.mouse_motion_inner(event, true);
    }

    fn mouse_motion_inner(&self, event: &NSEvent, dedup: bool) {
        let window_point = event.locationInWindow();
        let view_point = self.convertPoint_fromView(window_point, None);
        let frame = self.frame();

        if (view_point.x.is_sign_negative()
            || view_point.y.is_sign_negative()
            || view_point.x > frame.size.width
            || view_point.y > frame.size.height)
            && NSEvent::pressedMouseButtons() == 0
        {
            return;
        }

        let position =
            LogicalPosition::new(view_point.x, view_point.y).to_physical::<f64>(self.scale_factor());
        if dedup
            && !should_emit_synthetic_mouse_motion(self.ivars().last_mouse_location.get(), position)
        {
            return;
        }

        self.update_modifiers(event, false);
        self.ivars().last_mouse_location.set(Some(physical_position_key(position)));
        self.queue_event(WindowEvent::CursorMoved { device_id: DEVICE_ID, position });
    }
}
