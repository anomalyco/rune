//! Live macOS AppKit tests for `RuneNativeViewClip::performKeyEquivalent:` gating.
//!
//! Runs on the process's real main thread via [`crate::testing::on_main`] against an offscreen
//! `NSWindow` (`defer: true`) without opening any visible GUI window.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::ffi::CStr;
use std::mem;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::rc::Rc;
use std::sync::OnceLock;

use rune_objc::app_kit::{
    NSApplication, NSBackingStoreType, NSEvent, NSEventModifierFlags, NSEventType, NSResponder,
    NSTextField, NSView, NSWindow, NSWindowStyleMask,
};
use rune_objc::{
    AnyObject, BOOL, CGPoint, CGRect, CGSize, Class, Imp, NO, NSPoint, NSString, Retained, Sel,
    YES, class, from_objc_bool, ivar_ptr_mut, msg_send, msg_send_super, objc_bool, register_once,
    sel,
};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::system_material::PresentFlag;
use crate::{Env, NativeView, Runtime, el};

use super::NativeViews;

const IVAR_NAME: &CStr = c"_rune_ivars";

#[cfg(target_arch = "aarch64")]
const BOOL_GETTER_TYPES: &CStr = c"B@:";
#[cfg(not(target_arch = "aarch64"))]
const BOOL_GETTER_TYPES: &CStr = c"c@:";

#[cfg(target_arch = "aarch64")]
const BOOL_OBJ_TYPES: &CStr = c"B@:@";
#[cfg(not(target_arch = "aarch64"))]
const BOOL_OBJ_TYPES: &CStr = c"c@:@";

fn ns_view(slot: &NativeView) -> Retained<NSView> {
    let ptr = match slot.window_handle() {
        Ok(h) => match h.as_raw() {
            RawWindowHandle::AppKit(ak) => ak.ns_view.as_ptr().cast::<NSView>(),
            other => panic!("expected AppKit window handle, got {other:?}"),
        },
        Err(err) => panic!("expected live AppKit window handle on main thread, got {err:?}"),
    };
    // SAFETY: `slot` owns a live `ContainerView` (`NSView`) on the main thread while borrowed.
    unsafe { Retained::retain_raw(ptr) }.unwrap_or_else(|| panic!("null AppKit NSView pointer"))
}

unsafe extern "C-unwind" fn return_yes(_this: *mut AnyObject, _cmd: Sel) -> BOOL {
    YES
}

/// Focusable offscreen `NSView` standing in for Rune's winit content view.
fn key_equiv_root_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    register_once(&CLASS, class!(NSView), c"RuneNativeViewKeyEquivRoot", |b| {
        type BoolFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL;
        // SAFETY: selector encodings match `NSView`.
        unsafe {
            let yes = mem::transmute::<BoolFn, Imp>(return_yes);
            let _ = b.add_method(sel!(acceptsFirstResponder), yes, BOOL_GETTER_TYPES);
            let _ = b.add_method(sel!(canBecomeKeyView), yes, BOOL_GETTER_TYPES);
        }
    })
}

struct KeyEquivIvars {
    calls: Cell<usize>,
    focusable: bool,
}

unsafe fn read_spy_ivars<'a>(this: *mut AnyObject) -> Option<&'a Rc<KeyEquivIvars>> {
    // SAFETY: `this` is a live `RuneNativeViewKeyEquivSpy` with `_rune_ivars`.
    let slot = unsafe { ivar_ptr_mut::<*mut Rc<KeyEquivIvars>>(this, IVAR_NAME) }?;
    // SAFETY: reading aligned pointer-sized ivar initialized at allocation.
    let raw = unsafe { ptr::read(slot) };
    // SAFETY: non-null pointer remains live until `spy_dealloc`.
    unsafe { raw.as_ref() }
}

unsafe extern "C-unwind" fn spy_focusable(this: *mut AnyObject, _cmd: Sel) -> BOOL {
    // SAFETY: AppKit calls on a live `RuneNativeViewKeyEquivSpy`.
    objc_bool(unsafe { read_spy_ivars(this) }.is_some_and(|iv| iv.focusable))
}

unsafe extern "C-unwind" fn spy_perform_key_equivalent(
    this: *mut AnyObject,
    _cmd: Sel,
    _event: *mut NSEvent,
) -> BOOL {
    // SAFETY: AppKit calls on a live `RuneNativeViewKeyEquivSpy`.
    if let Some(iv) = unsafe { read_spy_ivars(this) } {
        iv.calls.set(iv.calls.get() + 1);
    }
    YES
}

unsafe extern "C-unwind" fn spy_dealloc(this: *mut AnyObject, _cmd: Sel) {
    // SAFETY: swaps `_rune_ivars` to null before freeing, then chains to `NSView::dealloc`.
    unsafe {
        if let Some(slot) = ivar_ptr_mut::<*mut Rc<KeyEquivIvars>>(this, IVAR_NAME) {
            let raw = ptr::replace(slot, ptr::null_mut());
            if !raw.is_null() {
                drop(catch_unwind(AssertUnwindSafe(|| drop(Box::from_raw(raw)))));
            }
        }
        let (): () = msg_send_super![this, class!(NSView), dealloc];
    }
}

/// Offscreen `NSView` that counts and consumes `performKeyEquivalent:` calls, simulating an
/// embedded `WKWebView` / `NSTextView` / `PDFView` handling `Cmd+*` shortcuts.
fn key_equiv_spy_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    register_once(&CLASS, class!(NSView), c"RuneNativeViewKeyEquivSpy", |b| {
        type BoolFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL;
        type KeyFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSEvent) -> BOOL;
        type VoidFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel);
        // SAFETY: ivar and selector encodings match `NSView`.
        unsafe {
            let _ = b.add_ivar::<*mut Rc<KeyEquivIvars>>(IVAR_NAME, c"^v");
            let foc = mem::transmute::<BoolFn, Imp>(spy_focusable);
            let _ = b.add_method(sel!(acceptsFirstResponder), foc, BOOL_GETTER_TYPES);
            let _ = b.add_method(sel!(canBecomeKeyView), foc, BOOL_GETTER_TYPES);
            let _ = b.add_method(
                sel!(performKeyEquivalent:),
                mem::transmute::<KeyFn, Imp>(spy_perform_key_equivalent),
                BOOL_OBJ_TYPES,
            );
            let _ = b.add_method(
                sel!(dealloc),
                mem::transmute::<VoidFn, Imp>(spy_dealloc),
                c"v@:",
            );
        }
    })
}

fn make_spy_view(frame: [f64; 4], focusable: bool) -> (Retained<NSView>, Rc<KeyEquivIvars>) {
    let rect = CGRect {
        origin: CGPoint { x: frame[0], y: frame[1] },
        size: CGSize { width: frame[2], height: frame[3] },
    };
    let state = Rc::new(KeyEquivIvars { calls: Cell::new(0), focusable });
    // SAFETY: main-thread `NSView` subclass allocation with `_rune_ivars` initialized before init.
    let view = unsafe {
        let alloc: *mut AnyObject = msg_send![key_equiv_spy_class(), alloc];
        assert!(!alloc.is_null(), "spy alloc returned nil");
        let slot = ivar_ptr_mut::<*mut Rc<KeyEquivIvars>>(alloc, IVAR_NAME).expect("missing ivar");
        ptr::write(slot, Box::into_raw(Box::new(Rc::clone(&state))));
        let raw: *mut NSView = msg_send![alloc, initWithFrame: rect];
        Retained::from_retained(raw).expect("spy initWithFrame: returned nil")
    };
    (view, state)
}

fn make_editable_text_field(rect: CGRect) -> Retained<NSTextField> {
    // SAFETY: main-thread `NSTextField` allocation and configuration.
    let tf = unsafe {
        let alloc: *mut AnyObject = msg_send![class!(NSTextField), alloc];
        let raw: *mut NSTextField = msg_send![alloc, initWithFrame: rect];
        Retained::from_retained(raw).expect("NSTextField initWithFrame: returned nil")
    };
    // SAFETY: `tf` is a live `NSTextField` on the AppKit main thread.
    unsafe {
        let (): () = msg_send![&tf, setEditable: YES];
        let (): () = msg_send![&tf, setSelectable: YES];
    }
    tf
}

struct OffscreenWindow {
    window: Retained<NSWindow>,
    root: Retained<NSView>,
}

impl OffscreenWindow {
    fn new(w: f64, h: f64) -> Self {
        // SAFETY: invoked on AppKit's real main thread via `crate::testing::on_main`.
        let _app = unsafe { NSApplication::shared_application() };
        let rect = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: w, height: h } };
        // SAFETY: main-thread `KeyEquivRootView` allocation and `initWithFrame:`.
        let root = unsafe {
            let alloc: *mut AnyObject = msg_send![key_equiv_root_class(), alloc];
            let raw: *mut NSView = msg_send![alloc, initWithFrame: rect];
            Retained::from_retained(raw).expect("root initWithFrame: returned nil")
        };
        // SAFETY: `defer: true` creates an offscreen window without ordering it front;
        // `init_with_content_rect` disables `releasedWhenClosed`.
        let window = unsafe {
            NSWindow::init_with_content_rect(
                rect,
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                NSBackingStoreType::Buffered,
                true,
            )
        };
        // SAFETY: `window` is a live `NSWindow` on the AppKit main thread.
        unsafe {
            let (): () = msg_send![&window, setAutorecalculatesKeyViewLoop: NO];
        }
        window.set_content_view(Some(&root));
        let root_resp: &NSResponder = &root;
        let _accepted = window.make_first_responder(Some(root_resp));
        Self { window, root }
    }

    fn root_view(&self) -> &NSView {
        &self.root
    }

    fn root_ptr(&self) -> Option<*const NSResponder> {
        let r: &NSResponder = &self.root;
        Some(ptr::from_ref(r))
    }

    fn first_responder(&self) -> Option<*const NSResponder> {
        self.window.first_responder().map(|r| r.as_ptr().cast_const())
    }
}

impl Drop for OffscreenWindow {
    fn drop(&mut self) {
        self.window.close();
    }
}

fn make_cmd_key_event(
    window: &NSWindow,
    chars: &str,
    key_code: u16,
    shift: bool,
) -> Retained<NSEvent> {
    let s = NSString::from_str(chars);
    let mut flags = NSEventModifierFlags::Command;
    if shift {
        flags |= NSEventModifierFlags::Shift;
    }
    // SAFETY: main-thread synthetic `NSEvent` factory returning a `+0` autoreleased event.
    unsafe {
        let raw: *mut NSEvent = msg_send![
            class!(NSEvent),
            keyEventWithType: NSEventType::KeyDown,
            location: NSPoint::new(0.0, 0.0),
            modifierFlags: flags,
            timestamp: 0.0_f64,
            windowNumber: window.window_number(),
            context: ptr::null::<AnyObject>(),
            characters: s.as_objc_ptr(),
            charactersIgnoringModifiers: s.as_objc_ptr(),
            isARepeat: NO,
            keyCode: key_code,
        ];
        Retained::retain_raw(raw).expect("synthetic Cmd key NSEvent")
    }
}

fn send_key_equivalent(view: &NSView, event: &NSEvent) -> bool {
    // SAFETY: main-thread AppKit `NSView::performKeyEquivalent:` call with a live `NSEvent`.
    from_objc_bool(unsafe { msg_send![view, performKeyEquivalent: event.as_ptr()] })
}

fn pump_focus<S: 'static>(rt: &mut Runtime<S>, host: &NativeViews) {
    if let Some(cmd) = rt.core_mut().take_native_view_focus_command() {
        host.schedule_focus(cmd);
    }
    host.flush_pending_focus();
    let events = host.take_focus_events();
    if !events.is_empty() {
        let (core, mut app) = rt.split_mut();
        let _changed = core.apply_native_view_focus_events(&mut app, events);
    }
    if let Some(cmd) = rt.core_mut().take_native_view_focus_command() {
        host.schedule_focus(cmd);
        host.flush_pending_focus();
    }
}

#[test]
fn perform_key_equivalent_gates_unfocused_inert_hidden_and_forwards_focused() {
    crate::testing::on_main();
}

// TODO(rune-objc): drop `MainThreadMarker` once `crate::testing` migrates.
fn perform_key_equivalent_gates_unfocused_inert_hidden_and_forwards_focused_on_main(
    _mtm: objc2::MainThreadMarker,
) {
    struct State {
        a: NativeView,
        b: NativeView,
        inert_a: bool,
        show_a: bool,
    }

    let slot_a = NativeView::new();
    let slot_b = NativeView::new();
    let clip_a = slot_a.inner.backend.clip_view().expect("clip a");
    let before_a = slot_a.inner.backend.before_stop_view().expect("before stop a");
    let (child_a, state_a) = make_spy_view([0.0, 0.0, 80.0, 40.0], true);
    let (child_b, state_b) = make_spy_view([0.0, 0.0, 80.0, 40.0], true);
    ns_view(&slot_a).add_subview(&child_a);
    ns_view(&slot_b).add_subview(&child_b);

    let win = OffscreenWindow::new(300.0, 200.0);
    let mut rt = Runtime::new(
        State { a: slot_a.clone(), b: slot_b.clone(), inert_a: false, show_a: true },
        |s, _| {
            let mut root = el().size(300.0, 200.0);
            if s.show_a {
                let mut ea = el().key("a").absolute(10.0, 10.0).size(80.0, 40.0).native_view(&s.a);
                if s.inert_a {
                    ea = el().inert().child(ea);
                }
                root = root.child(ea);
            }
            root.child(el().key("b").absolute(110.0, 10.0).size(80.0, 40.0).native_view(&s.b))
        },
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let mut host = NativeViews::new(Rc::new(Cell::new(PresentFlag::default())));
    host.sync_into_view(win.root_view(), rt.native_views(), 1.0);
    let cmd_c = make_cmd_key_event(&win.window, "c", 8, false);
    let child_a_resp: &NSResponder = &child_a;
    let child_b_resp: &NSResponder = &child_b;
    let before_a_resp: &NSResponder = &before_a;

    // Unfocused (firstResponder is Rune's content view): neither native view consumes Cmd+C.
    assert_eq!(win.first_responder(), win.root_ptr());
    assert!(!send_key_equivalent(win.root_view(), &cmd_c));
    assert!(!send_key_equivalent(&clip_a, &cmd_c));
    assert_eq!(state_a.calls.get(), 0);
    assert_eq!(state_b.calls.get(), 0);

    // Focused interactive slot_a forwards Cmd+C to child_a without waking sibling slot_b.
    assert!(win.window.make_first_responder(Some(child_a_resp)));
    assert!(send_key_equivalent(win.root_view(), &cmd_c));
    assert_eq!(state_a.calls.get(), 1);
    assert_eq!(state_b.calls.get(), 0);

    // Focused sibling slot_b receives Cmd+C without earlier-mounted slot_a hijacking it.
    assert!(win.window.make_first_responder(Some(child_b_resp)));
    assert!(send_key_equivalent(win.root_view(), &cmd_c));
    assert_eq!(state_a.calls.get(), 1);
    assert_eq!(state_b.calls.get(), 1);

    // El::inert suppresses performKeyEquivalent: immediately, even before deferred reclaim runs.
    assert!(win.window.make_first_responder(Some(child_a_resp)));
    rt.state.inert_a = true;
    rt.invalidate();
    rt.frame(0.016);
    host.sync_into_view(win.root_view(), rt.native_views(), 1.0);
    assert!(!send_key_equivalent(win.root_view(), &cmd_c));
    assert!(!send_key_equivalent(&clip_a, &cmd_c));
    assert_eq!(state_a.calls.get(), 1);
    assert_eq!(state_b.calls.get(), 1);
    pump_focus(&mut rt, &host);
    assert_eq!(win.first_responder(), win.root_ptr());

    // Restore interactivity, then hide/unmount slot_a while focused (before deferred reclaim).
    rt.state.inert_a = false;
    rt.invalidate();
    rt.frame(0.032);
    host.sync_into_view(win.root_view(), rt.native_views(), 1.0);
    assert!(win.window.make_first_responder(Some(child_a_resp)));
    rt.state.show_a = false;
    rt.invalidate();
    rt.frame(0.048);
    host.sync_into_view(win.root_view(), rt.native_views(), 1.0);
    assert!(clip_a.is_hidden());
    assert!(!send_key_equivalent(win.root_view(), &cmd_c));
    assert!(!send_key_equivalent(&clip_a, &cmd_c));
    assert_eq!(state_a.calls.get(), 1);

    // Re-show slot_a: focusing a TabStopView sentinel must not forward into ContainerView.
    rt.state.show_a = true;
    rt.invalidate();
    rt.frame(0.064);
    host.sync_into_view(win.root_view(), rt.native_views(), 1.0);
    assert!(win.window.make_first_responder(Some(before_a_resp)));
    assert!(!send_key_equivalent(win.root_view(), &cmd_c));
    assert_eq!(state_a.calls.get(), 1);

    // Detached clip view (no window) returns false.
    host.detach_all();
    assert!(!send_key_equivalent(&clip_a, &cmd_c));
    assert_eq!(state_a.calls.get(), 1);
}

#[test]
fn perform_key_equivalent_allows_focused_nstextfield_field_editor() {
    crate::testing::on_main();
}

// TODO(rune-objc): drop `MainThreadMarker` once `crate::testing` migrates.
fn perform_key_equivalent_allows_focused_nstextfield_field_editor_on_main(
    _mtm: objc2::MainThreadMarker,
) {
    // SAFETY: main-thread `NSView` allocation.
    let panel = unsafe {
        NSView::with_frame(CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width: 160.0, height: 60.0 },
        })
    };
    let tf = make_editable_text_field(CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize { width: 160.0, height: 28.0 },
    });
    let (spy, spy_state) = make_spy_view([0.0, 30.0, 160.0, 28.0], false);
    panel.add_subview(&tf);
    panel.add_subview(&spy);

    let slot = NativeView::new();
    ns_view(&slot).add_subview(&panel);

    let win = OffscreenWindow::new(260.0, 120.0);
    let mut rt = Runtime::new(
        slot.clone(),
        |s, _| el().size(260.0, 120.0).child(el().key("tf").size(160.0, 60.0).native_view(s)),
        (260.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let mut host = NativeViews::new(Rc::new(Cell::new(PresentFlag::default())));
    host.sync_into_view(win.root_view(), rt.native_views(), 1.0);
    let cmd_shift_k = make_cmd_key_event(&win.window, "k", 40, true);

    // Unfocused: field editor is not active, so ClipView blocks key equivalents.
    assert!(!send_key_equivalent(win.root_view(), &cmd_shift_k));
    assert_eq!(spy_state.calls.get(), 0);

    // Focused NSTextField (field editor holds firstResponder): ClipView forwards to super.
    rt.update(|_, tx| tx.focus("tf", true));
    rt.frame(0.016);
    pump_focus(&mut rt, &host);
    assert!(host.has_hosted_first_responder());
    assert!(send_key_equivalent(win.root_view(), &cmd_shift_k));
    assert_eq!(spy_state.calls.get(), 1);

    // Blurred back to Rune: ClipView stops forwarding key equivalents again.
    rt.update(|_, tx| tx.blur());
    rt.frame(0.032);
    pump_focus(&mut rt, &host);
    assert_eq!(win.first_responder(), win.root_ptr());
    assert!(!send_key_equivalent(win.root_view(), &cmd_shift_k));
    assert_eq!(spy_state.calls.get(), 1);

    host.detach_all();
}

crate::testing::register_main_thread_tests! {
    perform_key_equivalent_gates_unfocused_inert_hidden_and_forwards_focused => perform_key_equivalent_gates_unfocused_inert_hidden_and_forwards_focused_on_main,
    perform_key_equivalent_allows_focused_nstextfield_field_editor => perform_key_equivalent_allows_focused_nstextfield_field_editor_on_main,
}
