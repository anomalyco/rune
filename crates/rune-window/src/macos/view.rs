//! macOS `RuneView` (`NSView` subclass): input, gestures, cursor rects, first-mouse, Quick Look.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::fmt;
use std::ops::Range;
use std::ptr;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use rune_objc::app_kit::{
    NSApplication, NSCursor, NSEvent, NSEventPhase, NSEventType, NSTextInputContext,
    NSTrackingArea, NSTrackingRectTag, NSView, NSViewFrameDidChangeNotification, NSWindow,
};
use rune_objc::foundation::{
    NSArray, NSAttributedString, NSMutableAttributedString, NSNotFound, NSNotification,
    NSNotificationCenter, NSObject,
};
use rune_objc::{
    AnyObject, BOOL, Class, NO, NSInteger, NSPoint, NSRange, NSRect, NSSize, NSString, NSUInteger,
    Retained, Sel, Weak, YES, class, ivar_offset, msg_send, msg_send_super, objc_bool,
    register_once, sel,
};

use super::DEVICE_ID;
use super::app::RuneApplicationDelegate;
use super::cursor::{default_cursor, invisible_cursor};
use super::gestures::{
    CursorRectKind, PHASE_BEGAN, PHASE_CANCELLED, PHASE_CHANGED, PHASE_ENDED, PHASE_MAY_BEGIN,
    PHASE_NONE, PHASE_STATIONARY, cursor_rect_action, cursor_rect_inset_flags, gesture_phase,
    mouse_moved_tracking_options, physical_position_key, scroll_wheel_phase, swipe_button,
};
use super::hooks::{
    ActiveDirectKeyDown, KeyMetadataQueue, has_standard_menu_handler,
    invoke_standard_menu_handler, is_standard_menu_selector,
};
use super::keyboard::{ModLocationMask, create_key_event};
use super::objc::{
    ENC_BOOL_0, ENC_BOOL_OBJ, ENC_BOOL_SEL, ENC_OBJ_0, ENC_OBJ_PT, ENC_OBJ_RANGE_RANGEPTR,
    ENC_RANGE_0, ENC_RECT_RANGE_RANGEPTR, ENC_USIZE_OBJ, ENC_USIZE_PT, ENC_VOID_0, ENC_VOID_1,
    ENC_VOID_OBJ_RANGE, ENC_VOID_OBJ_RANGE_RANGE, ENC_VOID_RECT, ENC_VOID_SEL, IVAR_NAME,
    add_ivars_slot, add_m, add_protocol, drop_ivars_on_main, impl_objc_subclass, read_ivars,
    retain_obj, retain_static_str, take_ivars, write_ivars,
};
use super::view_ime::{LazyInputContext, MacosIme};
use super::window::RuneWindow;
use crate::dpi::{LogicalPosition, LogicalSize};
use crate::event::{DeviceEvent, ElementState, Modifiers, MouseScrollDelta, WindowEvent};
use crate::keyboard::Key;
use crate::platform::macos::{
    MacosA11yViewHandler, MacosDragDestination, MacosImeDocument, MacosResizeAction,
    MacosResizeGate, OptionAsAlt,
};

#[derive(Debug)]
pub(crate) struct CursorState {
    pub(crate) visible: bool,
    pub(crate) cursor: Retained<NSCursor>,
}

impl Default for CursorState {
    fn default() -> Self {
        Self { visible: true, cursor: default_cursor() }
    }
}

pub(crate) type HitTestFilter = Rc<dyn Fn(f32, f32) -> bool>;
pub(crate) type MediaKeyHandler = Arc<dyn Fn(i16, isize, usize) -> bool + Send + Sync>;

pub(crate) struct ViewState {
    app_delegate: Retained<RuneApplicationDelegate>,
    pub(crate) cursor_state: RefCell<CursorState>,
    pub(crate) last_mouse_location: Cell<Option<(u64, u64)>>,
    pub(crate) ime_position: Cell<NSPoint>,
    pub(crate) ime_size: Cell<NSSize>,
    pub(crate) modifiers: Cell<Modifiers>,
    pub(crate) phys_modifiers: RefCell<HashMap<Key, ModLocationMask>>,
    tracking_rect: Cell<Option<NSTrackingRectTag>>,
    pub(crate) ime: Cell<MacosIme>,
    pub(crate) input_source: RefCell<String>,
    pub(crate) ime_allowed: Cell<bool>,
    pub(crate) input_context: Cell<LazyInputContext>,
    pub(crate) marked_text: RefCell<Retained<NSMutableAttributedString>>,
    pub(crate) marked_origin: Cell<Option<usize>>,
    pub(crate) marked_selection: Cell<NSRange>,
    pub(crate) key_commands: RefCell<Vec<String>>,
    pub(crate) key_meta: RefCell<KeyMetadataQueue>,
    pub(crate) ime_document: RefCell<Option<MacosImeDocument>>,
    pub(crate) ime_clauses: RefCell<Option<(String, Vec<(Range<usize>, bool)>)>>,
    pub(crate) ime_replacement: Cell<Option<Range<usize>>>,
    pub(crate) active_key_down: RefCell<Vec<ActiveDirectKeyDown>>,
    pub(crate) pending_quick_look: Cell<Option<(f64, f64)>>,
    pub(crate) mouse_down_can_move_window: Cell<bool>,
    pub(crate) hit_test_filter: RefCell<Option<HitTestFilter>>,
    pub(crate) drag_destination: RefCell<Option<Rc<dyn MacosDragDestination>>>,
    pub(crate) a11y_handler: RefCell<Option<(u64, Rc<dyn MacosA11yViewHandler>)>>,
    pub(crate) fn_tracking_enabled: Cell<bool>,
    pub(crate) fn_transitions: RefCell<Vec<bool>>,
    pub(crate) media_key_handler: RefCell<Option<MediaKeyHandler>>,
    accepts_first_mouse: bool,
    ns_window: Weak<RuneWindow>,
    pub(crate) option_as_alt: Cell<OptionAsAlt>,
    resize_gate: Cell<MacosResizeGate>,
}

impl fmt::Debug for ViewState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ViewState")
            .field("ime_allowed", &self.ime_allowed.get())
            .field("accepts_first_mouse", &self.accepts_first_mouse)
            .field("mouse_down_can_move_window", &self.mouse_down_can_move_window.get())
            .finish_non_exhaustive()
    }
}

impl_objc_subclass!(RuneView => NSView);

static RAW_CLASS: OnceLock<&'static Class> = OnceLock::new();
static CLASS_AND_OFFSET: OnceLock<(&'static Class, isize)> = OnceLock::new();

#[inline]
unsafe fn view_ref<'a>(this: *mut AnyObject) -> Option<&'a RuneView> {
    // SAFETY: Caller passes a live `RuneView` receiver from `objc_msgSend`.
    unsafe { this.cast::<RuneView>().as_ref() }
}

unsafe extern "C-unwind" fn imp_yes(_this: *mut AnyObject, _cmd: Sel) -> BOOL { YES }
unsafe extern "C-unwind" fn imp_yes_ev(_this: *mut AnyObject, _cmd: Sel, _e: *mut NSEvent) -> BOOL { YES }
unsafe extern "C-unwind" fn imp_null(_this: *mut AnyObject, _cmd: Sel) -> *mut NSObject { ptr::null_mut() }
unsafe extern "C-unwind" fn imp_zero_pt(_this: *mut AnyObject, _cmd: Sel, _p: NSPoint) -> NSUInteger { 0 }

unsafe extern "C-unwind" fn imp_mouse_down_can_move(this: *mut AnyObject, _cmd: Sel) -> BOOL {
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    objc_bool(v.is_some_and(|v| v.ivars().mouse_down_can_move_window.get()))
}

unsafe extern "C-unwind" fn imp_hit_test(this: *mut AnyObject, _cmd: Sel, point: NSPoint) -> *mut NSView {
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    let Some(v) = v else { return ptr::null_mut() };
    if !v.passes_hit_test_filter(point) {
        return ptr::null_mut();
    }
    // SAFETY: Forwarding `hitTest:` to `NSView`'s superclass (`+0` return).
    unsafe { msg_send_super![this, class!(NSView), hitTest: point] }
}

unsafe extern "C-unwind" fn imp_responds_to(this: *mut AnyObject, _cmd: Sel, selector: Sel) -> BOOL {
    if this.is_null() || (is_standard_menu_selector(selector) && !has_standard_menu_handler()) {
        return NO;
    }
    // SAFETY: Forwarding `respondsToSelector:` to `NSView`'s superclass.
    unsafe { msg_send_super![this, class!(NSView), respondsToSelector: selector] }
}

unsafe extern "C-unwind" fn imp_menu_action(this: *mut AnyObject, cmd: Sel, _s: *mut AnyObject) {
    // SAFETY: Valid `RuneView` receiver on the main thread; `cmd` is the dispatched selector.
    let v = unsafe { view_ref(this) };
    if let Some(v) = v { invoke_standard_menu_handler(v, cmd); }
}

unsafe extern "C-unwind" fn imp_drag_entered(this: *mut AnyObject, _cmd: Sel, info: *const AnyObject) -> NSUInteger {
    // SAFETY: Valid `RuneView` receiver and `NSDraggingInfo` pointer from AppKit.
    let (v, info) = unsafe { (view_ref(this), info.as_ref()) };
    match (v, info) { (Some(v), Some(i)) => v.dispatch_dragging_entered(i), _ => 0 }
}

unsafe extern "C-unwind" fn imp_drag_updated(this: *mut AnyObject, _cmd: Sel, info: *const AnyObject) -> NSUInteger {
    // SAFETY: Valid `RuneView` receiver and `NSDraggingInfo` pointer from AppKit.
    let (v, info) = unsafe { (view_ref(this), info.as_ref()) };
    match (v, info) { (Some(v), Some(i)) => v.dispatch_dragging_updated(i), _ => 0 }
}

unsafe extern "C-unwind" fn imp_drag_exited(this: *mut AnyObject, _cmd: Sel, info: *const AnyObject) {
    // SAFETY: Valid `RuneView` receiver and optional `NSDraggingInfo` pointer from AppKit.
    let (v, info) = unsafe { (view_ref(this), info.as_ref()) };
    if let Some(v) = v { v.dispatch_dragging_exited(info); }
}

unsafe extern "C-unwind" fn imp_prepare_drag(this: *mut AnyObject, _cmd: Sel, info: *const AnyObject) -> BOOL {
    // SAFETY: Valid `RuneView` receiver and `NSDraggingInfo` pointer from AppKit.
    let (v, info) = unsafe { (view_ref(this), info.as_ref()) };
    objc_bool(matches!((v, info), (Some(v), Some(i)) if v.dispatch_prepare_for_drag(i)))
}

unsafe extern "C-unwind" fn imp_perform_drag(this: *mut AnyObject, _cmd: Sel, info: *const AnyObject) -> BOOL {
    // SAFETY: Valid `RuneView` receiver and `NSDraggingInfo` pointer from AppKit.
    let (v, info) = unsafe { (view_ref(this), info.as_ref()) };
    objc_bool(matches!((v, info), (Some(v), Some(i)) if v.dispatch_perform_drag(i)))
}

unsafe extern "C-unwind" fn imp_a11y_is_elem(this: *mut AnyObject, _cmd: Sel) -> BOOL {
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    objc_bool(v.is_some_and(RuneView::a11y_is_element))
}

unsafe extern "C-unwind" fn imp_a11y_children(this: *mut AnyObject, _cmd: Sel) -> *mut NSArray {
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    v.map_or_else(ptr::null_mut, RuneView::a11y_children)
}

unsafe extern "C-unwind" fn imp_a11y_focused(this: *mut AnyObject, _cmd: Sel) -> *mut NSObject {
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    v.map_or_else(ptr::null_mut, RuneView::a11y_focused_ui_element)
}

unsafe extern "C-unwind" fn imp_a11y_hit_test(this: *mut AnyObject, _cmd: Sel, pt: NSPoint) -> *mut NSObject {
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    v.map_or_else(ptr::null_mut, |v| v.a11y_hit_test(pt))
}

unsafe extern "C-unwind" fn imp_did_move_to_window(this: *mut AnyObject, _cmd: Sel) {
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    if let Some(v) = v {
        v.ivars().last_mouse_location.set(None);
        v.reset_tracking_rect();
    }
}

unsafe extern "C-unwind" fn imp_frame_did_change(this: *mut AnyObject, _cmd: Sel, _n: *mut NSNotification) {
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    if let Some(v) = v {
        v.ivars().last_mouse_location.set(None);
        v.reset_tracking_rect();
        if let Some(window) = v.ivars().ns_window.load() {
            let rect = v.frame();
            let physical = LogicalSize::new(rect.size.width, rect.size.height)
                .to_physical::<u32>(v.scale_factor());
            v.ivars().app_delegate.dispatch_resize_event(v, window.id(), physical);
        }
    }
}

unsafe extern "C-unwind" fn imp_did_change_backing(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() { return; }
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    if let Some(v) = v {
        v.ivars().last_mouse_location.set(None);
    }
    // SAFETY: Forwarding to `NSView::viewDidChangeBackingProperties`.
    unsafe { let (): () = msg_send_super![this, class!(NSView), viewDidChangeBackingProperties]; }
}

unsafe extern "C-unwind" fn imp_draw_rect(this: *mut AnyObject, _cmd: Sel, _rect: NSRect) {
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    if let Some(v) = v && let Some(window) = v.ivars().ns_window.load() {
        v.ivars().app_delegate.handle_redraw(window.id());
    }
}

unsafe extern "C-unwind" fn imp_input_context(this: *mut AnyObject, _cmd: Sel) -> *mut NSTextInputContext {
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    let Some(v) = v else { return ptr::null_mut() };
    let has_marked = v.ivars().marked_text.borrow().length() > 0;
    if v.ivars().input_context.get().should_expose(v.ivars().ime_allowed.get(), has_marked) {
        v.super_input_context().map_or_else(ptr::null_mut, Retained::autorelease)
    } else {
        ptr::null_mut()
    }
}

unsafe extern "C-unwind" fn imp_reset_cursor_rects(this: *mut AnyObject, _cmd: Sel) {
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    let Some(v) = v else { return };
    v.handle_reset_cursor_rects();
}

unsafe extern "C-unwind" fn imp_key_down(this: *mut AnyObject, _cmd: Sel, ev: *mut NSEvent) {
    // SAFETY: Valid `RuneView` and `NSEvent` pointers on the main thread.
    let (v, ev) = unsafe { (view_ref(this), ev.as_ref()) };
    if let (Some(v), Some(ev)) = (v, ev) { v.ime_handle_key_down(ev); }
}

unsafe extern "C-unwind" fn imp_key_up(this: *mut AnyObject, _cmd: Sel, ev: *mut NSEvent) {
    // SAFETY: Valid `RuneView` and `NSEvent` pointers on the main thread.
    let (v, ev) = unsafe { (view_ref(this), ev.as_ref()) };
    if let (Some(v), Some(ev)) = (v, ev) { v.ime_handle_key_up(ev); }
}

unsafe extern "C-unwind" fn imp_flags_changed(this: *mut AnyObject, _cmd: Sel, ev: *mut NSEvent) {
    // SAFETY: Valid `RuneView` and `NSEvent` pointers on the main thread.
    let (v, ev) = unsafe { (view_ref(this), ev.as_ref()) };
    if let (Some(v), Some(ev)) = (v, ev) {
        v.ivars().key_meta.borrow_mut().clear_active();
        v.update_modifiers(ev, true);
    }
}

unsafe extern "C-unwind" fn imp_insert_tab(this: *mut AnyObject, _cmd: Sel, _s: *mut AnyObject) {
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    if let Some(v) = v {
        let window = v.window();
        if window.first_responder().is_some_and(|r| ptr::eq(r.as_objc_ptr(), v.as_objc_ptr())) {
            // SAFETY: `window` and `v` are live AppKit objects on the main thread.
            unsafe { let (): () = msg_send![&*window, selectNextKeyView: v.as_objc_ptr()]; }
        }
    }
}

unsafe extern "C-unwind" fn imp_insert_backtab(this: *mut AnyObject, _cmd: Sel, _s: *mut AnyObject) {
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    if let Some(v) = v {
        let window = v.window();
        if window.first_responder().is_some_and(|r| ptr::eq(r.as_objc_ptr(), v.as_objc_ptr())) {
            // SAFETY: `window` and `v` are live AppKit objects on the main thread.
            unsafe { let (): () = msg_send![&*window, selectPreviousKeyView: v.as_objc_ptr()]; }
        }
    }
}

unsafe extern "C-unwind" fn imp_cancel_op(this: *mut AnyObject, _cmd: Sel, _s: *mut AnyObject) {
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    if let Some(v) = v { v.handle_cancel_operation(); }
}

unsafe extern "C-unwind" fn imp_mouse_down(this: *mut AnyObject, _cmd: Sel, ev: *mut NSEvent) {
    // SAFETY: Valid `RuneView` and `NSEvent` pointers on the main thread.
    let (v, ev) = unsafe { (view_ref(this), ev.as_ref()) };
    if let (Some(v), Some(ev)) = (v, ev) {
        v.ime_finish_marked_text_on_mouse_down(ev);
        v.mouse_motion(ev);
        v.mouse_click(ev, ElementState::Pressed);
    }
}

unsafe extern "C-unwind" fn imp_mouse_up(this: *mut AnyObject, _cmd: Sel, ev: *mut NSEvent) {
    // SAFETY: Valid `RuneView` and `NSEvent` pointers on the main thread.
    let (v, ev) = unsafe { (view_ref(this), ev.as_ref()) };
    if let (Some(v), Some(ev)) = (v, ev) {
        v.mouse_motion(ev);
        v.mouse_click(ev, ElementState::Released);
    }
}

unsafe extern "C-unwind" fn imp_mouse_motion(this: *mut AnyObject, _cmd: Sel, ev: *mut NSEvent) {
    // SAFETY: Valid `RuneView` and `NSEvent` pointers on the main thread.
    let (v, ev) = unsafe { (view_ref(this), ev.as_ref()) };
    if let (Some(v), Some(ev)) = (v, ev) { v.mouse_motion(ev); }
}

unsafe extern "C-unwind" fn imp_mouse_entered(this: *mut AnyObject, _cmd: Sel, _ev: *mut NSEvent) {
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    if let Some(v) = v {
        v.ivars().last_mouse_location.set(None);
        v.queue_event(WindowEvent::CursorEntered { device_id: DEVICE_ID });
    }
}

unsafe extern "C-unwind" fn imp_mouse_exited(this: *mut AnyObject, _cmd: Sel, _ev: *mut NSEvent) {
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    if let Some(v) = v {
        v.ivars().last_mouse_location.set(None);
        v.queue_event(WindowEvent::CursorLeft { device_id: DEVICE_ID });
    }
}

unsafe extern "C-unwind" fn imp_scroll_wheel(this: *mut AnyObject, _cmd: Sel, ev: *mut NSEvent) {
    // SAFETY: Valid `RuneView` and `NSEvent` pointers on the main thread.
    let (v, ev) = unsafe { (view_ref(this), ev.as_ref()) };
    if let (Some(v), Some(ev)) = (v, ev) { v.handle_scroll_wheel(ev); }
}

unsafe extern "C-unwind" fn imp_magnify(this: *mut AnyObject, _cmd: Sel, ev: *mut NSEvent) {
    // SAFETY: Valid `RuneView` and `NSEvent` pointers on the main thread.
    let (v, ev) = unsafe { (view_ref(this), ev.as_ref()) };
    if let (Some(v), Some(ev)) = (v, ev) {
        v.mouse_motion_if_changed(ev);
        v.update_modifiers(ev, false);
        if let Some(phase) = gesture_phase(ev.phase()) {
            v.queue_event(WindowEvent::PinchGesture {
                device_id: DEVICE_ID,
                delta: ev.magnification(),
                phase,
            });
        }
    }
}

unsafe extern "C-unwind" fn imp_smart_magnify(this: *mut AnyObject, _cmd: Sel, ev: *mut NSEvent) {
    // SAFETY: Valid `RuneView` and `NSEvent` pointers on the main thread.
    let (v, ev) = unsafe { (view_ref(this), ev.as_ref()) };
    if let (Some(v), Some(ev)) = (v, ev) {
        v.mouse_motion_if_changed(ev);
        v.update_modifiers(ev, false);
        v.queue_event(WindowEvent::DoubleTapGesture { device_id: DEVICE_ID });
    }
}

unsafe extern "C-unwind" fn imp_rotate(this: *mut AnyObject, _cmd: Sel, ev: *mut NSEvent) {
    // SAFETY: Valid `RuneView` and `NSEvent` pointers on the main thread.
    let (v, ev) = unsafe { (view_ref(this), ev.as_ref()) };
    if let (Some(v), Some(ev)) = (v, ev) {
        v.mouse_motion_if_changed(ev);
        v.update_modifiers(ev, false);
        if let Some(phase) = gesture_phase(ev.phase()) {
            v.queue_event(WindowEvent::RotationGesture {
                device_id: DEVICE_ID,
                delta: ev.rotation(),
                phase,
            });
        }
    }
}

unsafe extern "C-unwind" fn imp_swipe(this: *mut AnyObject, _cmd: Sel, ev: *mut NSEvent) {
    // SAFETY: Valid `RuneView` and `NSEvent` pointers on the main thread.
    let (v, ev) = unsafe { (view_ref(this), ev.as_ref()) };
    if let (Some(v), Some(ev)) = (v, ev) { v.handle_swipe(ev); }
}

unsafe extern "C-unwind" fn imp_pressure(this: *mut AnyObject, _cmd: Sel, ev: *mut NSEvent) {
    // SAFETY: Valid `RuneView` and `NSEvent` pointers on the main thread.
    let (v, ev) = unsafe { (view_ref(this), ev.as_ref()) };
    if let (Some(v), Some(ev)) = (v, ev) {
        // SAFETY: `ev` is a live `NSEvent`; `pressure` is `f32` and `stage` is `NSInteger`.
        let (pressure, stage): (f32, NSInteger) =
            unsafe { (msg_send![ev, pressure], msg_send![ev, stage]) };
        v.queue_event(WindowEvent::TouchpadPressure {
            device_id: DEVICE_ID,
            pressure,
            stage: stage as i64,
        });
    }
}

unsafe extern "C-unwind" fn imp_accepts_first_mouse(this: *mut AnyObject, _cmd: Sel, ev: *mut NSEvent) -> BOOL {
    // SAFETY: Valid `RuneView` and optional `NSEvent` pointers on the main thread.
    let (v, ev) = unsafe { (view_ref(this), ev.as_ref()) };
    let Some(v) = v else { return NO };
    let accepts = v.ivars().accepts_first_mouse;
    super::gestures::record_first_mouse(if accepts { ev } else { None });
    objc_bool(accepts)
}

unsafe extern "C-unwind" fn imp_quick_look(this: *mut AnyObject, _cmd: Sel, ev: *mut NSEvent) {
    // SAFETY: Valid `RuneView` and `NSEvent` pointers on the main thread.
    let (v, ev) = unsafe { (view_ref(this), ev.as_ref()) };
    if let (Some(v), Some(ev)) = (v, ev) { v.handle_quick_look(ev); }
}

unsafe extern "C-unwind" fn imp_has_marked(this: *mut AnyObject, _cmd: Sel) -> BOOL {
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    objc_bool(v.is_some_and(RuneView::ime_has_marked_text))
}

unsafe extern "C-unwind" fn imp_marked_range(this: *mut AnyObject, _cmd: Sel) -> NSRange {
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    v.map_or(NSRange::new(NSNotFound as NSUInteger, 0), RuneView::ime_marked_range)
}

unsafe extern "C-unwind" fn imp_selected_range(this: *mut AnyObject, _cmd: Sel) -> NSRange {
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    v.map_or(NSRange::new(NSNotFound as NSUInteger, 0), RuneView::ime_selected_range)
}

unsafe extern "C-unwind" fn imp_set_marked(
    this: *mut AnyObject,
    _cmd: Sel,
    string: *const AnyObject,
    sel_range: NSRange,
    rep_range: NSRange,
) {
    // SAFETY: Valid `RuneView` and text object pointers from `NSTextInputClient`.
    let (v, s) = unsafe { (view_ref(this), string.as_ref()) };
    if let (Some(v), Some(s)) = (v, s) { v.ime_set_marked_text(s, sel_range, rep_range); }
}

unsafe extern "C-unwind" fn imp_unmark(this: *mut AnyObject, _cmd: Sel) {
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    if let Some(v) = v { v.ime_unmark_text(); }
}

unsafe extern "C-unwind" fn imp_valid_attrs(this: *mut AnyObject, _cmd: Sel) -> *mut NSArray {
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    v.map_or_else(ptr::null_mut, |v| v.ime_valid_attributes().autorelease())
}

unsafe extern "C-unwind" fn imp_attr_substr(
    this: *mut AnyObject,
    _cmd: Sel,
    range: NSRange,
    actual: *mut NSRange,
) -> *mut NSAttributedString {
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    v.and_then(|v| v.ime_attributed_substring(range, actual))
        .map_or_else(ptr::null_mut, Retained::autorelease)
}

unsafe extern "C-unwind" fn imp_first_rect(
    this: *mut AnyObject,
    _cmd: Sel,
    range: NSRange,
    actual: *mut NSRange,
) -> NSRect {
    if !actual.is_null() {
        // SAFETY: `actual` is AppKit's non-null `NSRangePointer` out-parameter.
        unsafe { *actual = range };
    }
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    v.map_or_else(NSRect::default, RuneView::ime_first_rect)
}

unsafe extern "C-unwind" fn imp_insert_text(
    this: *mut AnyObject,
    _cmd: Sel,
    string: *const AnyObject,
    rep_range: NSRange,
) {
    // SAFETY: Valid `RuneView` and text object pointers from `NSTextInputClient`.
    let (v, s) = unsafe { (view_ref(this), string.as_ref()) };
    if let (Some(v), Some(s)) = (v, s) { v.ime_insert_text(s, rep_range); }
}

unsafe extern "C-unwind" fn imp_do_command(this: *mut AnyObject, _cmd: Sel, command: Sel) {
    // SAFETY: Valid `RuneView` receiver on the main thread.
    let v = unsafe { view_ref(this) };
    if let Some(v) = v { v.ime_do_command_by_selector(command); }
}

unsafe extern "C-unwind" fn imp_dealloc(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() { return; }
    let (_, offset) = RuneView::class_and_offset();
    // SAFETY: `_rune_ivars` holds null or `Box<ViewState>`; swap to null before `super dealloc`
    // and dispatch off-main drops onto the main queue because `ViewState` owns `Rc`/`RefCell`.
    unsafe {
        let raw = take_ivars::<ViewState>(this, offset);
        if !raw.is_null() {
            drop_ivars_on_main(raw);
        }
        let (): () = msg_send_super![this, class!(NSView), dealloc];
    }
}

type FnV0 = unsafe extern "C-unwind" fn(*mut AnyObject, Sel);
type FnVObj = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject);
type FnVEv = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSEvent);
type FnB0 = unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL;
type FnDrag = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *const AnyObject) -> NSUInteger;
type FnDragB = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *const AnyObject) -> BOOL;
type FnRng0 = unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> NSRange;

impl RuneView {
    fn class_and_offset() -> (&'static Class, isize) {
        *CLASS_AND_OFFSET.get_or_init(|| {
            let cls = register_once(&RAW_CLASS, class!(NSView), c"RuneView", |b| {
                add_ivars_slot(b);
                add_protocol(b, c"NSTextInputClient");
                // SAFETY: Every IMP matches its `NSView` / `NSTextInputClient` selector ABI and
                // Objective-C type encoding (with `B` on aarch64 and `c` on x86_64).
                unsafe {
                    add_m!(b, sel!(isFlipped), imp_yes, FnB0, ENC_BOOL_0);
                    add_m!(b, sel!(acceptsFirstResponder), imp_yes, FnB0, ENC_BOOL_0);
                    add_m!(b, sel!(mouseDownCanMoveWindow), imp_mouse_down_can_move, FnB0, ENC_BOOL_0);
                    add_m!(b, sel!(hitTest:), imp_hit_test, unsafe extern "C-unwind" fn(*mut AnyObject, Sel, NSPoint) -> *mut NSView, ENC_OBJ_PT);
                    add_m!(b, sel!(respondsToSelector:), imp_responds_to, unsafe extern "C-unwind" fn(*mut AnyObject, Sel, Sel) -> BOOL, ENC_BOOL_SEL);
                    for s in [
                        sel!(undo:), sel!(redo:), sel!(cut:), sel!(copy:),
                        sel!(paste:), sel!(selectAll:), sel!(performMiniaturize:), sel!(performClose:),
                    ] {
                        add_m!(b, s, imp_menu_action, FnVObj, ENC_VOID_1);
                    }
                    add_m!(b, sel!(draggingEntered:), imp_drag_entered, FnDrag, ENC_USIZE_OBJ);
                    add_m!(b, sel!(draggingUpdated:), imp_drag_updated, FnDrag, ENC_USIZE_OBJ);
                    add_m!(b, sel!(draggingExited:), imp_drag_exited, unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *const AnyObject), ENC_VOID_1);
                    add_m!(b, sel!(prepareForDragOperation:), imp_prepare_drag, FnDragB, ENC_BOOL_OBJ);
                    add_m!(b, sel!(performDragOperation:), imp_perform_drag, FnDragB, ENC_BOOL_OBJ);
                    add_m!(b, sel!(isAccessibilityElement), imp_a11y_is_elem, FnB0, ENC_BOOL_0);
                    add_m!(b, sel!(accessibilityChildren), imp_a11y_children, unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut NSArray, ENC_OBJ_0);
                    add_m!(b, sel!(accessibilityFocusedUIElement), imp_a11y_focused, unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut NSObject, ENC_OBJ_0);
                    add_m!(b, sel!(accessibilityHitTest:), imp_a11y_hit_test, unsafe extern "C-unwind" fn(*mut AnyObject, Sel, NSPoint) -> *mut NSObject, ENC_OBJ_PT);
                    add_m!(b, sel!(viewDidMoveToWindow), imp_did_move_to_window, FnV0, ENC_VOID_0);
                    add_m!(b, sel!(frameDidChange:), imp_frame_did_change, unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSNotification), ENC_VOID_1);
                    add_m!(b, sel!(viewDidChangeBackingProperties), imp_did_change_backing, FnV0, ENC_VOID_0);
                    add_m!(b, sel!(drawRect:), imp_draw_rect, unsafe extern "C-unwind" fn(*mut AnyObject, Sel, NSRect), ENC_VOID_RECT);
                    add_m!(b, sel!(inputContext), imp_input_context, unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut NSTextInputContext, ENC_OBJ_0);
                    add_m!(b, sel!(touchBar), imp_null, unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut NSObject, ENC_OBJ_0);
                    add_m!(b, sel!(resetCursorRects), imp_reset_cursor_rects, FnV0, ENC_VOID_0);
                    add_m!(b, sel!(keyDown:), imp_key_down, FnVEv, ENC_VOID_1);
                    add_m!(b, sel!(keyUp:), imp_key_up, FnVEv, ENC_VOID_1);
                    add_m!(b, sel!(flagsChanged:), imp_flags_changed, FnVEv, ENC_VOID_1);
                    add_m!(b, sel!(insertTab:), imp_insert_tab, FnVObj, ENC_VOID_1);
                    add_m!(b, sel!(insertBacktab:), imp_insert_backtab, FnVObj, ENC_VOID_1);
                    add_m!(b, sel!(cancelOperation:), imp_cancel_op, FnVObj, ENC_VOID_1);
                    for s in [sel!(mouseDown:), sel!(rightMouseDown:), sel!(otherMouseDown:)] {
                        add_m!(b, s, imp_mouse_down, FnVEv, ENC_VOID_1);
                    }
                    for s in [sel!(mouseUp:), sel!(rightMouseUp:), sel!(otherMouseUp:)] {
                        add_m!(b, s, imp_mouse_up, FnVEv, ENC_VOID_1);
                    }
                    for s in [sel!(mouseMoved:), sel!(mouseDragged:), sel!(rightMouseDragged:), sel!(otherMouseDragged:)] {
                        add_m!(b, s, imp_mouse_motion, FnVEv, ENC_VOID_1);
                    }
                    add_m!(b, sel!(mouseEntered:), imp_mouse_entered, FnVEv, ENC_VOID_1);
                    add_m!(b, sel!(mouseExited:), imp_mouse_exited, FnVEv, ENC_VOID_1);
                    add_m!(b, sel!(scrollWheel:), imp_scroll_wheel, FnVEv, ENC_VOID_1);
                    add_m!(b, sel!(magnifyWithEvent:), imp_magnify, FnVEv, ENC_VOID_1);
                    add_m!(b, sel!(smartMagnifyWithEvent:), imp_smart_magnify, FnVEv, ENC_VOID_1);
                    add_m!(b, sel!(rotateWithEvent:), imp_rotate, FnVEv, ENC_VOID_1);
                    add_m!(b, sel!(swipeWithEvent:), imp_swipe, FnVEv, ENC_VOID_1);
                    add_m!(b, sel!(pressureChangeWithEvent:), imp_pressure, FnVEv, ENC_VOID_1);
                    add_m!(b, sel!(_wantsKeyDownForEvent:), imp_yes_ev, unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSEvent) -> BOOL, ENC_BOOL_OBJ);
                    add_m!(b, sel!(acceptsFirstMouse:), imp_accepts_first_mouse, unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSEvent) -> BOOL, ENC_BOOL_OBJ);
                    add_m!(b, sel!(quickLookWithEvent:), imp_quick_look, FnVEv, ENC_VOID_1);
                    add_m!(b, sel!(hasMarkedText), imp_has_marked, FnB0, ENC_BOOL_0);
                    add_m!(b, sel!(markedRange), imp_marked_range, FnRng0, ENC_RANGE_0);
                    add_m!(b, sel!(selectedRange), imp_selected_range, FnRng0, ENC_RANGE_0);
                    add_m!(b, sel!(setMarkedText:selectedRange:replacementRange:), imp_set_marked, unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *const AnyObject, NSRange, NSRange), ENC_VOID_OBJ_RANGE_RANGE);
                    add_m!(b, sel!(unmarkText), imp_unmark, FnV0, ENC_VOID_0);
                    add_m!(b, sel!(validAttributesForMarkedText), imp_valid_attrs, unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut NSArray, ENC_OBJ_0);
                    add_m!(b, sel!(attributedSubstringForProposedRange:actualRange:), imp_attr_substr, unsafe extern "C-unwind" fn(*mut AnyObject, Sel, NSRange, *mut NSRange) -> *mut NSAttributedString, ENC_OBJ_RANGE_RANGEPTR);
                    add_m!(b, sel!(characterIndexForPoint:), imp_zero_pt, unsafe extern "C-unwind" fn(*mut AnyObject, Sel, NSPoint) -> NSUInteger, ENC_USIZE_PT);
                    add_m!(b, sel!(firstRectForCharacterRange:actualRange:), imp_first_rect, unsafe extern "C-unwind" fn(*mut AnyObject, Sel, NSRange, *mut NSRange) -> NSRect, ENC_RECT_RANGE_RANGEPTR);
                    add_m!(b, sel!(insertText:replacementRange:), imp_insert_text, unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *const AnyObject, NSRange), ENC_VOID_OBJ_RANGE);
                    add_m!(b, sel!(doCommandBySelector:), imp_do_command, unsafe extern "C-unwind" fn(*mut AnyObject, Sel, Sel), ENC_VOID_SEL);
                    add_m!(b, sel!(dealloc), imp_dealloc, FnV0, ENC_VOID_0);
                }
            });
            let offset = ivar_offset(cls, IVAR_NAME).expect("RuneView _rune_ivars");
            (cls, offset)
        })
    }

    pub(crate) fn class() -> &'static Class {
        Self::class_and_offset().0
    }

    #[inline]
    pub(crate) fn ivars(&self) -> &ViewState {
        let (_, offset) = Self::class_and_offset();
        // SAFETY: `RuneView` is initialized with `ViewState` in `new` and cleared only in `-dealloc`.
        unsafe { read_ivars::<ViewState>(self.as_objc_ptr(), offset) }
            .expect("RuneView ivars missing")
    }

    #[inline]
    pub(crate) fn to_ns_view(&self) -> Retained<NSView> {
        retain_obj::<NSView>(self)
    }

    pub(crate) fn new(
        app_delegate: &RuneApplicationDelegate,
        window: &RuneWindow,
        accepts_first_mouse: bool,
        option_as_alt: OptionAsAlt,
    ) -> Retained<Self> {
        let (cls, offset) = Self::class_and_offset();
        let state = ViewState {
            app_delegate: app_delegate.retain(),
            cursor_state: RefCell::default(),
            last_mouse_location: Cell::new(None),
            ime_position: Cell::new(NSPoint::new(0.0, 0.0)),
            ime_size: Cell::new(NSSize::new(0.0, 0.0)),
            modifiers: Cell::default(),
            phys_modifiers: RefCell::default(),
            tracking_rect: Cell::new(None),
            ime: Cell::default(),
            input_source: RefCell::default(),
            ime_allowed: Cell::new(false),
            input_context: Cell::default(),
            marked_text: RefCell::new(NSMutableAttributedString::new()),
            marked_origin: Cell::new(None),
            marked_selection: Cell::new(NSRange::new(0, 0)),
            key_commands: RefCell::default(),
            key_meta: RefCell::default(),
            ime_document: RefCell::new(None),
            ime_clauses: RefCell::new(None),
            ime_replacement: Cell::new(None),
            active_key_down: RefCell::default(),
            pending_quick_look: Cell::new(None),
            mouse_down_can_move_window: Cell::new(true),
            hit_test_filter: RefCell::new(None),
            drag_destination: RefCell::new(None),
            a11y_handler: RefCell::new(None),
            fn_tracking_enabled: Cell::new(false),
            fn_transitions: RefCell::default(),
            media_key_handler: RefCell::new(None),
            accepts_first_mouse,
            ns_window: Weak::new(window),
            option_as_alt: Cell::new(option_as_alt),
            resize_gate: Cell::new(MacosResizeGate::Initializing),
        };
        // SAFETY: `alloc` + writing `_rune_ivars` + designated `-[NSView init]` returns a `+1`
        // `RuneView` (or releases `raw` on failure, firing `imp_dealloc`).
        let inited: *mut Self = unsafe {
            let raw: *mut AnyObject = msg_send![cls, alloc];
            assert!(!raw.is_null(), "RuneView alloc returned NULL");
            write_ivars(raw, offset, state);
            let obj: *mut AnyObject = msg_send![raw, init];
            obj.cast::<Self>()
        };
        // SAFETY: `inited` is `+1` retained per the `init` method family.
        let this = unsafe { Retained::from_retained(inited) }.expect("RuneView init failed");
        app_delegate.register_view(window.id(), &this);

        this.set_posts_frame_changed_notifications(true);
        let center = NSNotificationCenter::default_center();
        // SAFETY: `NSViewFrameDidChangeNotification` is an immutable AppKit `NSString *` constant.
        let notif_name = unsafe { retain_static_str(NSViewFrameDidChangeNotification) };
        // SAFETY: `frameDidChange:` matches `NSViewFrameDidChangeNotification` observer signature.
        unsafe {
            center.add_observer_selector(
                this.as_any_object(),
                sel!(frameDidChange:),
                Some(&notif_name),
                Some(this.as_any_object()),
            );
        }

        // SAFETY: Valid `NSTrackingArea` owned by `this` using `InVisibleRect`.
        let tracking_area = unsafe {
            NSTrackingArea::with_rect(
                NSRect::default(),
                mouse_moved_tracking_options(),
                Some(this.as_any_object()),
            )
        };
        this.add_tracking_area(&tracking_area);
        this
    }

    fn handle_reset_cursor_rects(&self) {
        let bounds = self.bounds();
        let cursor_state = self.ivars().cursor_state.borrow();
        let is_default_arrow = cursor_state.visible
            && cursor_state.cursor.is_equal(Some(default_cursor().as_any_object()));
        let (inset_edges, inset_top) = if cursor_state.visible && !is_default_arrow {
            NSView::window(self)
                .map_or((false, false), |w| cursor_rect_inset_flags(w.style_mask()))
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
                let cursor = invisible_cursor();
                // SAFETY: `self` and `cursor` are live main-thread AppKit objects.
                unsafe { let (): () = msg_send![self, addCursorRect: rect, cursor: cursor.as_ptr()]; }
            }
            Some((CursorRectKind::Custom, rect)) => {
                // SAFETY: `self` and `cursor_state.cursor` are live main-thread AppKit objects.
                unsafe {
                    let (): () =
                        msg_send![self, addCursorRect: rect, cursor: cursor_state.cursor.as_ptr()];
                }
            }
        }
    }

    fn handle_cancel_operation(&self) {
        // SAFETY: AppKit invokes `cancelOperation:` on the main thread.
        let app = unsafe { NSApplication::shared_application() };
        let Some(event) = app.current_event() else { return };
        self.update_modifiers(&event, false);
        let key_event = create_key_event(&event, true, event.is_a_repeat());
        self.queue_event(WindowEvent::KeyboardInput {
            device_id: DEVICE_ID,
            event: key_event,
            is_synthetic: false,
        });
    }

    fn handle_scroll_wheel(&self, event: &NSEvent) {
        self.mouse_motion_if_changed(event);
        let (x, y) = (event.scrolling_delta_x(), event.scrolling_delta_y());
        let delta = if event.has_precise_scrolling_deltas() {
            MouseScrollDelta::PixelDelta(LogicalPosition::new(x, y).to_physical(self.scale_factor()))
        } else {
            MouseScrollDelta::LineDelta(x as f32, y as f32)
        };
        let phase = scroll_wheel_phase(event.momentum_phase(), event.phase());
        self.update_modifiers(event, false);
        if self.ivars().app_delegate.allows_device_events() {
            self.ivars().app_delegate.maybe_queue_device_event(DeviceEvent::MouseWheel { delta });
        }
        self.queue_event(WindowEvent::MouseWheel { device_id: DEVICE_ID, delta, phase });
    }

    fn handle_swipe(&self, event: &NSEvent) {
        const _: () = {
            assert!(PHASE_NONE == NSEventPhase::None.0 as u64);
            assert!(PHASE_BEGAN == NSEventPhase::Began.0 as u64);
            assert!(PHASE_STATIONARY == NSEventPhase::Stationary.0 as u64);
            assert!(PHASE_CHANGED == NSEventPhase::Changed.0 as u64);
            assert!(PHASE_ENDED == NSEventPhase::Ended.0 as u64);
            assert!(PHASE_CANCELLED == NSEventPhase::Cancelled.0 as u64);
            assert!(PHASE_MAY_BEGIN == NSEventPhase::MayBegin.0 as u64);
        };
        // SAFETY: `event` is a live `NSEvent`; `deltaX`/`deltaY` return `CGFloat` (`f64`).
        let (dx, dy): (f64, f64) = unsafe { (msg_send![event, deltaX], msg_send![event, deltaY]) };
        let Some(button) = swipe_button(dx, dy, event.phase().0 as u64) else { return };
        self.mouse_motion_if_changed(event);
        self.update_modifiers(event, false);
        self.queue_event(WindowEvent::MouseInput { device_id: DEVICE_ID, state: ElementState::Pressed, button });
        self.queue_event(WindowEvent::MouseInput { device_id: DEVICE_ID, state: ElementState::Released, button });
    }

    fn handle_quick_look(&self, event: &NSEvent) {
        let window_point: NSPoint = if event.event_type() == NSEventType::KeyDown {
            NSView::window(self)
                .map(|w| {
                    // SAFETY: Live `NSWindow` on the main thread responding to `mouseLocationOutsideOfEventStream`.
                    unsafe { msg_send![&*w, mouseLocationOutsideOfEventStream] }
                })
                .unwrap_or_else(|| event.location_in_window())
        } else {
            event.location_in_window()
        };
        let view_point = self.convert_point_from_view(window_point, None);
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
        self.ivars().pending_quick_look.set(Some((view_point.x, view_point.y)));
        let position = LogicalPosition::new(view_point.x, view_point.y)
            .to_physical::<f64>(self.scale_factor());
        self.update_modifiers(event, false);
        self.ivars().last_mouse_location.set(Some(physical_position_key(position)));
        self.queue_event(WindowEvent::CursorMoved { device_id: DEVICE_ID, position });
    }

    fn reset_tracking_rect(&self) {
        if let Some(tag) = self.ivars().tracking_rect.take() {
            // SAFETY: `tag` was returned by `addTrackingRect:...` on `self`.
            unsafe { let (): () = msg_send![self, removeTrackingRect: tag]; }
        }
        let rect = self.frame();
        // SAFETY: Adding tracking rect owned by `self` on the main thread.
        let tag: NSTrackingRectTag = unsafe {
            msg_send![
                self,
                addTrackingRect: rect,
                owner: self.as_objc_ptr(),
                userData: ptr::null_mut::<c_void>(),
                assumeInside: objc_bool(false),
            ]
        };
        if tag != 0 {
            self.ivars().tracking_rect.set(Some(tag));
        }
    }

    pub(crate) fn window(&self) -> Retained<RuneWindow> {
        self.ivars().ns_window.load().expect("RuneView must have a RuneWindow")
    }

    pub(crate) fn window_opt(&self) -> Option<Retained<NSWindow>> {
        NSView::window(self)
    }

    pub(crate) fn queue_event(&self, event: WindowEvent) {
        self.ivars().app_delegate.maybe_queue_window_event(self.window().id(), event);
    }

    pub(crate) fn mark_ready_for_resize_events(&self) {
        let mut gate = self.ivars().resize_gate.get();
        gate.mark_ready();
        self.ivars().resize_gate.set(gate);
    }

    pub(crate) fn on_frame_did_change_resize(&self, event_handler_in_use: bool) -> MacosResizeAction {
        let mut gate = self.ivars().resize_gate.get();
        let action = gate.on_frame_did_change(event_handler_in_use);
        self.ivars().resize_gate.set(gate);
        action
    }

    pub(crate) fn should_dispatch_deferred_resize(&self, generation: u64) -> bool {
        self.ivars().resize_gate.get().should_dispatch_deferred(generation)
    }

    pub(crate) fn dispatch_keyboard_event(
        &self,
        event: WindowEvent,
        meta: super::hooks::KeyEventMetadata,
    ) {
        self.ivars().app_delegate.dispatch_keyboard_event(self, self.window().id(), event, meta);
    }

    pub(crate) fn view_state(&self) -> &ViewState {
        self.ivars()
    }

    pub(crate) fn scale_factor(&self) -> f64 {
        NSView::window(self)
            .map_or_else(|| self.window().backing_scale_factor(), |w| w.backing_scale_factor())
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
        // SAFETY: Calling `-[NSView inputContext]` on the main thread lazily instantiates and
        // returns a `+0` `NSTextInputContext *` (or null).
        let raw: *mut NSTextInputContext =
            unsafe { msg_send_super![self, class!(NSView), inputContext] };
        // SAFETY: Retains the `+0` `NSTextInputContext *` if non-null.
        let ctx = unsafe { Retained::retain_raw(raw) };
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
        let raw: *mut NSTextInputContext =
            unsafe { msg_send_super![self, class!(NSView), inputContext] };
        // SAFETY: Retains the `+0` `NSTextInputContext *` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    pub(crate) fn is_active_first_responder(&self) -> bool {
        let Some(window) = NSView::window(self) else { return false };
        if !window.is_key_window() { return false; }
        window.first_responder().is_some_and(|r| ptr::eq(r.as_objc_ptr(), self.as_objc_ptr()))
    }

    pub(crate) fn current_input_source(&self) -> String {
        self.input_context()
            .and_then(|ctx| {
                // SAFETY: `ctx` is a live `NSTextInputContext`; getter returns `NSString *` or null.
                let raw: *const AnyObject = unsafe { msg_send![&*ctx, selectedKeyboardInputSource] };
                if raw.is_null() {
                    None
                } else {
                    // SAFETY: `raw` is a non-null live `NSString *`.
                    let s = unsafe { NSString::read_ptr(raw) };
                    Some(s)
                }
            })
            .unwrap_or_default()
    }

    pub(crate) fn mouse_motion_if_changed(&self, event: &NSEvent) {
        self.mouse_motion_inner(event, true);
    }
}
